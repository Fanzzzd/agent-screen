//! Serves control requests from Agent Sessions. Coordinates are in points
//! relative to the display's top-left corner, the same space as screenshots.

use super::off;
use super::server::{ControlError, Reply};
use super::shared_app::{self, Beside};
use crate::core::Core;
use crate::keychord::KeyChord;
use crate::mac::devtools::{self, Route};
use crate::mac::input::{Button, Sent};
use crate::mac::screenshot::{self, Format};
use crate::mac::windows::Grab;
use crate::mac::{app, ax, cg, windows};
use crate::model::{
    ControlAsk, DEFAULT_SIZE, DisplayId, Disposition, EndReason, FrameRequest, Origin, Owner, Rect,
    Wait, WindowTarget, frame_in_shot, shot_scale,
};
use crate::numbers;
use agent_screen_model::access::{self, Authority, ChatAction, Instruction, Refusal};
use agent_screen_model::app_turn::What;
use agent_screen_model::autonomy;
use agent_screen_model::bring_out::Refusal as BringOutRefusal;
use agent_screen_model::held::{self, Held};
use agent_screen_model::input_queue::Action;
use agent_screen_model::new_window::{self, Follow, Next};
use agent_screen_model::placement::{self, AppSighting, Holder, NamedApp, PutAway, WindowSighting};
use agent_screen_model::presence::Presence;
use agent_screen_model::real_click;
use agent_screen_model::request::{Answer, HelpAsked, Kind, NamedWindow, Resolution, Woken};
use agent_screen_model::session::Orphans;
use agent_screen_model::shared_app::{
    Center, ClickEnd, ElementPress, Front, bound_click_reaches, element_press,
};
use agent_screen_model::takeover_end::{Hearing, Step};
use agent_screen_model::window_turn;
use base64::Engine;
use futures::FutureExt;
use gpui::{App, AsyncApp, Entity, WeakEntity};
use objc2::MainThreadMarker;
use serde_json::{Map, Value, json};
use std::time::{Duration, Instant};

type Params = Map<String, Value>;

struct CallGuard {
    dropped: std::sync::Arc<std::sync::Mutex<Vec<(String, u64)>>>,
    started_at: Instant,
    key: String,
    finished: bool,
}

impl CallGuard {
    fn finish(mut self, core: &Entity<Core>, cx: &mut AsyncApp) {
        self.finished = true;
        let key = std::mem::take(&mut self.key);
        core.update(cx, |c, _| {
            c.drain_dropped_calls();
            let now_ms = c.elapsed_ms();
            c.displays.sessions.note_call_end(&key, now_ms);
        });
    }
}

impl Drop for CallGuard {
    fn drop(&mut self) {
        if !self.finished
            && !self.key.is_empty()
            && let Ok(mut g) = self.dropped.lock()
        {
            g.push((
                std::mem::take(&mut self.key),
                self.started_at.elapsed().as_millis() as u64,
            ));
        }
    }
}

pub async fn handle(
    core: Entity<Core>,
    connection: u64,
    method: &str,
    mut p: Params,
    cx: &mut AsyncApp,
) -> Reply {
    // Agent Screen's own, never a caller's to set.
    p.remove(AIMED_POPUP);
    // A phone's handle goes to the phone (ADR 0033): none of what follows
    // for Mac windows, menus and pop-ups applies to it.
    if !method.starts_with("debug")
        && !matches!(method, "createDisplay" | "useDisplay")
        && let Some(id) = Args(&p).int("displayId")
        && let Some(phone) = super::phone::phone_for(&core, id as DisplayId, cx)
    {
        return super::phone::on_display(
            &core,
            connection,
            method,
            id as DisplayId,
            &phone,
            &Args(&p),
            cx,
        )
        .await
        .and_then(reply);
    }
    // A click, drag, scroll, element action or launch focuses the agent's
    // window too: hand key focus back to the user's window in a shared app
    // once it's done, as after keys.
    let pointer = matches!(
        method,
        "click" | "drag" | "mouseUp" | "scroll" | "elementAction" | "launchApp"
    )
    .then(|| Args(&p).int("displayId"))
    .flatten()
    .map(|id| id as DisplayId);
    let timeline = recorded(method, &p);
    let shown = Args(&p).int("displayId").map(|id| id as DisplayId);
    let user_disp = shown.is_some_and(|id| is_user_display(&core, id, cx));
    let call_guard = (!method.starts_with("debug"))
        .then(|| {
            let named_key = Args(&p).string("sessionKey").filter(|s| !s.is_empty());
            core.update(cx, |c, cx| {
                c.drain_dropped_calls();
                let now_ms = c.elapsed_ms();
                let (key, rebound) =
                    c.begin_session_call(connection, named_key.as_deref(), shown, now_ms);
                if rebound {
                    cx.notify();
                }
                let key = key?;
                Some(CallGuard {
                    dropped: c.dropped_calls.clone(),
                    started_at: c.started_at_instant(),
                    key,
                    finished: false,
                })
            })
        })
        .flatten();
    // Window Turn (ADR 0030) and structured negotiation (#412): the state,
    // purpose, promise, and expected duration the call carries.
    let turn = super::turn::turn_arg(&p)?;
    let purpose = super::turn::purpose_arg(&p)?;
    let promise = super::turn::promise_arg(&p, turn)?;
    let _expect_secs = super::turn::expect_seconds_arg(&p)?;
    let turn_window = Args(&p).int("windowId").map(|w| w as u32);
    let agent_call = !method.starts_with("debug") && !user_disp;
    let only_turn = method == "setDisposition" && !p.contains_key("disposition");
    // A call that names a window away on a visit fails at once.
    if agent_call
        && let (Some(id), Some(window)) = (shown, turn_window)
        && !matches!(method, "waitForChange" | "placeWindow")
        && !only_turn
        && let Some(error) = super::turn::away_error(&core, id, window, cx)
    {
        if let Some(guard) = call_guard {
            guard.finish(&core, cx);
        }
        return Err(error);
    }
    let turn_call = shown
        .filter(|_| agent_call)
        .and_then(|id| super::turn::call_kind(method).map(|call| (id, call)));
    // Ends with the call however it ends, an early return or a cancel
    // included, so the window never stays busy.
    let call_turn =
        turn_call.map(|(id, call)| super::turn::CallTurn::start(&core, id, turn_window, call, cx));
    if !user_disp
        && matches!(method, "click" | "mouseDown" | "key" | "type")
        && let Some(id) = shown
    {
        // A menu the last input closed, as Return choosing its item, may
        // still be fading out, and a click then gets lost.
        let closed = CLOSED.with(|m| m.borrow_mut().remove(&id).unwrap_or_default());
        until_faded(&core, id, closed, cx).await;
        menu_still_open(id, method, cx).await?;
    }
    // The pop-up a click, a press or a drag's press is aimed at goes with
    // the call to whichever route takes it, and into the Input Queue with
    // one that waits there: each checks again, as it presses, that the
    // pop-up is what it hits (#348, `aimed_at`).
    if !user_disp
        && matches!(method, "click" | "mouseDown" | "drag")
        && let Some(id) = shown
        && let Some(aim) = popup_still_open(&core, id, method, &p, cx).await?
    {
        p.insert(AIMED_POPUP.into(), aim.to_json());
    }
    // A pop-up an earlier click opened may close by this input: the
    // watches of those clicks end here (ADR 0028).
    if let Some(id) = shown
        && (agent_screen_model::popup_hold::is_next_input(method)
            || matches!(method, "mouseDown" | "move"))
    {
        crate::mac::popups::acted(id);
    }
    // The pop-up that holds the session's grant open on this display, for
    // this input to end (ADR 0028).
    let held = shown.and_then(|id| {
        core.read_with(cx, |c, _| {
            c.input_queue
                .queue
                .popup_hold()
                .filter(|hold| hold.owner.display == id)
                .map(|hold| hold.request)
        })
    });
    // What this input does to a held pop-up: typing keeps the hold
    // (`popup_hold::Next`).
    let next = agent_screen_model::popup_hold::Next::of(
        method,
        p.get("keys").and_then(Value::as_str),
        p.get("text").and_then(Value::as_str),
    );
    // The menus open at the agent's last call, for this input.
    let seen = shown
        .map(|id| MENUS.with(|m| m.borrow().get(&id).cloned().unwrap_or_default()))
        .unwrap_or_default();
    let mut reply = handle_one(core.clone(), connection, method, p, cx).await;
    if let Some(call_turn) = call_turn {
        call_turn.end(&core, cx);
    }
    if let Some(guard) = call_guard {
        guard.finish(&core, cx);
    }
    // The window place_window placed, when the agent named it by app:
    // `windowId`, or the placed window's own.
    let turn_window = turn_window.or_else(|| {
        let r = reply.as_ref().ok()?;
        r.get("windowId")
            .or_else(|| r.get("window")?.get("windowId"))
            .and_then(Value::as_u64)
            .map(|w| w as u32)
            .filter(|_| method == "placeWindow")
    });
    // The turn, purpose, and yield promise take effect as the call ends: for
    // the window it names, or every window on the display for computer's calls.
    // `inputQueue` carries `purpose` for its queue request, not Window Turns.
    if method != "inputQueue"
        && (turn.is_some() || purpose.is_some())
        && let Some(id) = shown
    {
        let every = turn_window.is_none()
            && (super::turn::reply_scope(method, None).is_none() || method == "setDisposition");
        if turn_window.is_some() || every {
            super::turn::apply_turn(&core, id, turn_window, turn, purpose, promise, cx).await;
        }
    }
    // A call that names a window without reading or acting on it, as
    // place_window or launch_app, counts as use of it (ADR 0030).
    if agent_call
        && turn_call.is_none()
        && let Some(id) = shown
        && let Some(w) = turn_window.or_else(|| {
            reply
                .as_ref()
                .ok()
                .and_then(|r| r.get("window")?.get("windowId")?.as_u64())
                .map(|w| w as u32)
        })
    {
        core.update(cx, |c, _| {
            let now = c.elapsed_ms();
            c.displays.turns.touch(id, w, now);
        });
    }
    if agent_call && let Some(id) = shown {
        super::turn::attach(
            &core,
            id,
            super::turn::reply_scope(method, turn_window),
            &mut reply,
            cx,
        );
    }
    // The menus the agent's next input may be meant for.
    if !user_disp
        && let Some(id) = shown
        && matches!(
            method,
            "screenshot"
                | "windowState"
                | "listWindows"
                | "click"
                | "mouseDown"
                | "mouseUp"
                | "move"
                | "drag"
                | "scroll"
                | "key"
                | "holdKey"
                | "type"
                | "elementAction"
        )
    {
        // An input may have chosen an item of a menu open before it, which
        // stays on screen a moment (#276). Other calls change no menu.
        let chooses = matches!(
            method,
            "click" | "mouseUp" | "drag" | "key" | "holdKey" | "type" | "elementAction"
        );
        let waited = !chooses || reply.is_err();
        let before = seen.clone();
        // A screenshot's pop-ups were read as it was taken: what it shows,
        // not what is left once a grant has put the user's front app back
        // (#348).
        let shot = (method == "screenshot")
            .then(|| SHOT.with(|s| s.borrow_mut().remove(&id)))
            .flatten();
        let menus = match shot {
            Some((menus, windows)) => {
                SHOWN.with(|m| m.borrow_mut().insert(id, windows));
                agent_screen_model::open_menu::open(&menus)
            }
            None => off(cx, move || windows::menus_after_input(id, &before, waited)).await,
        };
        // The agent's own input may have closed the pop-ups it saw, and a
        // pointer move may not: a hover opens a submenu.
        if reply.is_ok()
            && !matches!(
                method,
                "screenshot" | "windowState" | "listWindows" | "move"
            )
        {
            SHOWN.with(|m| m.borrow_mut().remove(&id));
        }
        // Under a pop-up's hold, typing is meant for the field the real
        // click focused, as a search box whose results the pop-up shows.
        if method == "type"
            && held.is_none()
            && agent_screen_model::open_menu::typed_into_menu(&seen, &menus)
            && let Ok(object) = &mut reply
        {
            let note = match object.get("note").and_then(Value::as_str) {
                Some(note) => format!("{note} {TYPED_INTO_MENU}"),
                None => TYPED_INTO_MENU.to_string(),
            };
            object.insert("note".into(), json!(note));
        }
        if chooses {
            let closed = agent_screen_model::open_menu::closed_by(&seen, &menus);
            CLOSED.with(|m| m.borrow_mut().insert(id, closed));
        }
        MENUS.with(|m| m.borrow_mut().insert(id, menus));
    }
    // The session's next input on the display is over: once it ran, the
    // grant its real click's pop-up held open ends, and the user's front
    // app comes back. Typing keeps it, and so do Return, Escape and Tab
    // while a pop-up of the app is still open after them. One that was
    // refused, or waits, sent nothing, and the hold goes on
    // (`Queue::next_input`). Run or cut short, it may have closed the
    // pop-up itself.
    if let Some(request) = held
        && agent_screen_model::popup_hold::is_next_input(method)
    {
        use agent_screen_model::popup_hold::Next;
        let sent = reply.is_ok();
        let window = core.read_with(cx, |c, _| {
            c.input_queue
                .queue
                .popup_hold()
                .filter(|hold| hold.request == request)
                .map(|hold| hold.window)
        });
        let open_after = match window {
            Some(window) if sent && next == Next::MovesOn => {
                off(cx, move || {
                    crate::mac::popups::held_open(request, window).is_some()
                })
                .await
            }
            _ => false,
        };
        let ended = core.update(cx, |c, cx| {
            let ended = c.input_queue.next_input(request, next, sent, open_after);
            if ended {
                log::info!("input queue: the next input ran; the pop-up's hold ends");
                cx.notify();
            }
            ended
        });
        if !ended
            && sent
            && next != Next::Other
            && let Ok(object) = &mut reply
        {
            let note = match object.get("note").and_then(Value::as_str) {
                Some(note) => format!("{note} {TYPED_UNDER_HOLD}"),
                None => TYPED_UNDER_HOLD.to_string(),
            };
            object.insert("note".into(), json!(note));
        }
    }
    if let Some((id, event)) = timeline
        && reply.is_ok()
    {
        crate::mac::recording::note(id, event);
    }
    if !user_disp
        && let Some(id) = pointer
        && let Some(forwarder) = core.read_with(cx, |c, _| c.existing_forwarder(id))
    {
        forwarder.keys_done().await;
    }
    reply
}

thread_local! {
    /// The pop-up menus open on each display after the agent's last call.
    static MENUS: std::cell::RefCell<std::collections::HashMap<DisplayId, Vec<u32>>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
    /// The pop-up menus the agent's last input on each display closed,
    /// which may still be fading out.
    static CLOSED: std::cell::RefCell<std::collections::HashMap<DisplayId, Vec<u32>>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
    /// The windows a press can reach that the agent's last screenshot of
    /// each display showed, front to back: what a click is aimed at
    /// (`open_menu::aimed_popup`).
    static SHOWN: std::cell::RefCell<std::collections::HashMap<DisplayId, Vec<Listed>>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
    /// The pop-ups on a display and the windows a press can reach, as its
    /// screenshot was taken, from the screenshot's handler to `handle`.
    static SHOT: std::cell::RefCell<std::collections::HashMap<DisplayId, Shot>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

use agent_screen_model::open_menu::{Listed, Menu};

/// What was on a display as its screenshot was taken: its pop-ups, and the
/// windows a press can reach, front to back.
type Shot = (Vec<Menu>, Vec<Listed>);

/// The parameter that carries the pop-up a click, a press or a drag's
/// press is aimed at from `handle` to the press (`Aimed`). Set by `handle`
/// only.
pub(super) const AIMED_POPUP: &str = "aimedPopup";

/// The pop-up a press is aimed at: `open_menu::aimed_popup` of the agent's
/// last screenshot, at the press's point.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Aimed {
    /// The pop-up's window.
    window: u32,
    /// Where the press goes, in global points, as `press_point` resolved
    /// it for the look that found the pop-up.
    at: (f64, f64),
}

impl Aimed {
    fn to_json(self) -> Value {
        json!({ "window": self.window, "x": self.at.0, "y": self.at.1 })
    }
}

/// The pop-up a click, press or drag is aimed at (`AIMED_POPUP`), if any.
fn aimed_popup(p: &Args<'_>) -> Option<Aimed> {
    let aim = p.0.get(AIMED_POPUP)?;
    Some(Aimed {
        window: aim.get("window")?.as_u64()? as u32,
        at: (aim.get("x")?.as_f64()?, aim.get("y")?.as_f64()?),
    })
}

/// Where the Agent Pointer is on display `id`, in global points: where a
/// press without coordinates goes.
fn pointer_point(core: &Entity<Core>, id: DisplayId, cx: &mut AsyncApp) -> Option<(f64, f64)> {
    let bounds = cg::display_bounds(id);
    core.read_with(cx, |c, _| {
        c.displays
            .get(id)
            .and_then(|d| d.pointer)
            .map(|p| (p.x, p.y))
    })
    .map(|(x, y)| (bounds.x + x, bounds.y + y))
}

/// Where the press of a click, a press or a drag goes, in global points:
/// its coordinates, a drag's start, and for a press without coordinates
/// the Agent Pointer. Resolved here for every such call, so the look for
/// the pop-up it is aimed at is at the point the press goes to. None when
/// the call has no such point, which is its own error.
fn press_point(
    core: &Entity<Core>,
    id: DisplayId,
    method: &str,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Option<(f64, f64)> {
    let (x, y) = match method {
        "drag" => (p.number("fromX"), p.number("fromY")),
        _ => (p.number("x"), p.number("y")),
    };
    match (x, y) {
        (Some(x), Some(y)) => global(core, id, x, y, cx).ok(),
        _ if method == "mouseDown" => pointer_point(core, id, cx),
        _ => None,
    }
}

/// The refusal of a click, press or drag aimed at a pop-up that is no
/// longer at its point, with nothing sent.
fn popup_closed(id: DisplayId, p: &Args<'_>) -> ControlError {
    let (action, x, y) = match (p.number("fromX"), p.number("fromY")) {
        (Some(x), Some(y)) => ("drag", Some(x), Some(y)),
        _ => ("click", p.number("x"), p.number("y")),
    };
    let at = match (x, y) {
        (Some(x), Some(y)) => format!(" at ({}, {})", x as i64, y as i64),
        _ => " under the pointer".into(),
    };
    ControlError::failed(format!(
        "{} It was a pop-up the app drew{at}, and the {action} would have landed on the window under it. Some apps show their pop-ups only while they are in front, and close them when the user's front app comes back. Take a screenshot and open the pop-up again, with real_input: true if a background click opens none: Agent Screen then keeps the app in front until your next action on this display. Choose in the pop-up in that next call",
        menu_closed(id, action),
    ))
}

/// The one check of a press aimed at a pop-up, which every route a press
/// can take makes just before it presses: an accessibility press, a
/// title-bar grab, a press or drag through the DevTools pipe, a slider's
/// drag, and a request for the user's pointer, whose loan makes it again
/// before each event (`loan`). What a press at `at` hits now must be the
/// pop-up (`open_menu::press_reaches`), by the hit test and the rule the
/// input thread uses for a posted press as it goes out
/// (`Forwarder::click_in`, `button`, `drag`). Otherwise the pop-up closed
/// or moved since `handle`'s first look, the route would press the window
/// under it, and the call is refused with nothing sent.
async fn aimed_at(
    id: DisplayId,
    p: &Args<'_>,
    aim: Option<Aimed>,
    at: (f64, f64),
    cx: &mut AsyncApp,
) -> Result<(), ControlError> {
    let Some(aim) = aim else {
        return Ok(());
    };
    let hit = off(cx, move || crate::mac::input::press_hit_at(at)).await;
    if agent_screen_model::open_menu::press_reaches(aim.window, hit) {
        return Ok(());
    }
    log::info!(
        "input: a press at {at:?} now finds {hit:?} there, not the pop-up {} it is aimed at; nothing sent",
        aim.window
    );
    forget_shown(id);
    Err(popup_closed(id, p))
}

/// Wait until no menu the agent's last input closed (`closed`) is still
/// fading out on display `id`: a click in that time gets lost
/// (`agent_screen_model::open_menu::closing`). 400 ms at most, and not
/// in a Takeover, where the input is refused at once: control is checked
/// after every look.
async fn until_faded(core: &Entity<Core>, id: DisplayId, closed: Vec<u32>, cx: &mut AsyncApp) {
    use agent_screen_model::open_menu::{FADED_WAIT_MS, LOOK_EVERY_MS, closing};
    if closed.is_empty() {
        return;
    }
    let closed = std::sync::Arc::new(closed);
    // One deadline for all of it, slow WindowServer queries too.
    let deadline = cx
        .background_executor()
        .timer(Duration::from_millis(FADED_WAIT_MS));
    let wait = async {
        while !takeover(core, id, cx) {
            let closed = closed.clone();
            let fading = off(cx, move || closing(&closed, &windows::menus_on(id))).await;
            if !fading || takeover(core, id, cx) {
                return;
            }
            cx.background_executor()
                .timer(Duration::from_millis(LOOK_EVERY_MS))
                .await;
        }
    };
    futures::future::select(std::pin::pin!(wait), deadline).await;
}

/// `type`'s note when its text went to a menu open before and after it.
const TYPED_INTO_MENU: &str = "A menu was open, and still is, so the text went to the menu, not to a field: type-ahead in an open menu moves its highlight and chooses nothing. Press Return to choose the highlighted item, or Escape to close the menu.";

/// The note on keys and text sent while a real click's pop-up holds its
/// app in front (ADR 0028).
const TYPED_UNDER_HOLD: &str = "The app stays in front for the pop-up your real click opened, so results it shows for what you type stay open. Take a screenshot, then choose in the pop-up with a normal click. Return, Escape or Tab end the hold unless a pop-up of the app is still open after them.";

/// Refuse a click or key meant for a menu that closed since the agent's
/// last call. macOS ends an app's open menu at the user's next click or
/// key anywhere, their own screen included, and the agent's input would
/// land on the page under it instead (#48, #79).
async fn menu_still_open(
    id: DisplayId,
    method: &str,
    cx: &mut AsyncApp,
) -> Result<(), ControlError> {
    let seen = MENUS.with(|m| m.borrow().get(&id).cloned().unwrap_or_default());
    if seen.is_empty() {
        return Ok(());
    }
    let listed = off(cx, move || windows::menus_on(id)).await;
    if agent_screen_model::open_menu::input_may_go(&seen, &listed) {
        return Ok(());
    }
    let open = agent_screen_model::open_menu::open(&listed);
    MENUS.with(|m| m.borrow_mut().insert(id, open));
    let action = match method {
        "type" => "typing",
        "key" => "key",
        _ => "click",
    };
    Err(ControlError::failed(format!(
        "{} macOS closes an app's open menu at the user's next click or key anywhere, on their own screen too. For a pop-up button or a web page's select, call act_on_element set_value with the item's exact full title: it chooses the item with the menu closed. Otherwise take a screenshot, open the menu again and choose its item in the next call, with act_on_element press on the item or a click on it",
        menu_closed(id, action)
    )))
}

/// How every refusal of an input meant for a closed menu begins.
fn menu_closed(id: DisplayId, action: &str) -> String {
    format!(
        "the menu open on display {id} closed before this {action}, with no choice made, so nothing was sent."
    )
}

/// The pop-up a click, a press or a drag's press is aimed at: one its app
/// drew itself, as a chat app's profile card or its "more" menu, that the
/// agent's last screenshot showed in front at the point the press goes to
/// (`press_point`, `open_menu::aimed_popup`). Refused when it has closed
/// since: the press would land on the window under it (#348). Such an app
/// closes its pop-ups when it leaves the front, as when a grant the
/// Autonomy Mode opened ends. This is the first look; the route that
/// presses looks again as it does (`aimed_at`).
async fn popup_still_open(
    core: &Entity<Core>,
    id: DisplayId,
    method: &str,
    p: &Params,
    cx: &mut AsyncApp,
) -> Result<Option<Aimed>, ControlError> {
    // A release aims at nothing, and a point outside the screenshot is
    // the call's own error.
    let Some(at) = press_point(core, id, method, &Args(p), cx) else {
        return Ok(None);
    };
    let aim = SHOWN.with(|m| {
        m.borrow()
            .get(&id)
            .and_then(|shown| agent_screen_model::open_menu::aimed_popup(shown, at))
    });
    let Some(aim) = aim else {
        return Ok(None);
    };
    let now = off(cx, crate::mac::input::reachable_listed).await;
    if agent_screen_model::open_menu::aim_holds(&aim, at, &now) {
        return Ok(Some(Aimed {
            window: aim.window,
            at,
        }));
    }
    forget_shown(id);
    Err(popup_closed(id, &Args(p)))
}

/// A click aimed at a pop-up was refused: the same click again goes to
/// what is there now.
fn forget_shown(id: DisplayId) {
    SHOWN.with(|m| m.borrow_mut().remove(&id));
}

/// The timeline line an agent action adds to a recording of its display:
/// the action and its arguments, in screenshot pixels as the agent gave them.
fn recorded(method: &str, p: &Params) -> Option<(DisplayId, Value)> {
    let id = Args(p).int("displayId")? as DisplayId;
    if !crate::mac::recording::is_recording(id) {
        return None;
    }
    let kept = matches!(
        method,
        "click"
            | "mouseDown"
            | "mouseUp"
            | "move"
            | "drag"
            | "scroll"
            | "type"
            | "key"
            | "holdKey"
            | "elementAction"
            | "launchApp"
            | "placeWindow"
            | "requestHelp"
            | "withdrawHelp"
            | "requestControl"
            | "withdrawControlRequest"
            | "windowAccess"
    );
    if !kept {
        return None;
    }
    let mut event = serde_json::Map::new();
    event.insert("action".into(), json!(method));
    for (key, value) in p {
        if key != "displayId" && key != "sessionKey" && !value.is_null() {
            event.insert(key.clone(), value.clone());
        }
    }
    Some((id, Value::Object(event)))
}

async fn handle_one(
    core: Entity<Core>,
    connection: u64,
    method: &str,
    p: Params,
    cx: &mut AsyncApp,
) -> Reply {
    let p = Args(&p);
    let scoped_display = (!matches!(method, "createDisplay" | "useDisplay")
        && !method.starts_with("debug"))
    .then(|| p.int("displayId"))
    .flatten()
    .map(|id| id as DisplayId);
    // Capture the display's kind, lifetime, owner session, ended state, and any
    // recorded ending BEFORE any async wait (permissions or screen-lock check)
    // so a detach, dismissal, or handle reuse during that wait never binds a
    // stale request to a newer lifetime or loses the owner / close reason.
    let initial_binding = scoped_display.map(|id| {
        let (binding, ending) = core.read_with(cx, |c, _| {
            let binding = c.displays.get(id).map(|d| DisplayBinding {
                id,
                kind: d.kind,
                lifetime: d.lifetime,
                session: d.owner.as_ref().map(|o| o.session_key.clone()),
                ended: d.ended,
            });
            let ending = if binding.is_none() {
                c.displays.endings.get(id).cloned()
            } else {
                None
            };
            (binding, ending)
        });
        (id, binding, ending)
    });
    // A phone has its own access rules and needs no Mac permission.
    if method == "useDisplay" && p.string("phone").is_some() {
        return super::phone::use_phone(&core, connection, &p, cx)
            .await
            .and_then(reply);
    }
    // A setting that is off answers before any permission prompt.
    if method == "useDisplay" && !crate::autonomy::user_displays() {
        return Err(user_displays_off());
    }
    if needs_permissions(method) {
        permitted(cx).await?;
        if cx
            .background_executor()
            .spawn(async { cg::screen_locked() })
            .await
        {
            return Err(ControlError::with_code(
                "locked",
                "The Mac's screen is locked, so macOS blocks input and screenshots on \
                 every display. Wait and retry after the user unlocks it, or call \
                 request_help to ask for them.",
            ));
        }
        if let Some((id, binding, initial_ending)) = &initial_binding {
            match binding {
                Some(binding) => {
                    let named = p.string("sessionKey").filter(|k| !k.is_empty());
                    let (unchanged, own, reason) = core.read_with(cx, |c, _| {
                        let mine = named.as_ref().or_else(|| c.sessions.get(&connection));
                        let own = mine.is_some() && binding.session.as_ref() == mine;
                        let unchanged = c.displays.get(binding.id).is_some_and(|d| {
                            d.kind == binding.kind
                                && d.lifetime == binding.lifetime
                                && d.ended == binding.ended
                                && d.owner.as_ref().map(|o| o.session_key.as_str())
                                    == binding.session.as_deref()
                        });
                        let reason = binding
                            .ended
                            .or_else(|| {
                                c.displays
                                    .ended_reason_for_lifetime(binding.id, binding.lifetime)
                            })
                            .unwrap_or(EndReason::Finished);
                        (unchanged, own, reason)
                    });
                    if !unchanged {
                        return Err(ended_error(binding.id, binding.kind, reason, own));
                    }
                    if own
                        && binding.ended.is_none()
                        && binding.kind == crate::model::DisplayKind::User
                    {
                        live_user_display_guard(&core, binding, cx)?;
                    }
                }
                None => {
                    // The display was not attached/created when the request arrived.
                    let named = p.string("sessionKey").filter(|k| !k.is_empty());
                    let (exists_now, own_ending) = core.read_with(cx, |c, _| {
                        let exists = c.displays.get(*id).is_some();
                        let mine = named.as_ref().or_else(|| c.sessions.get(&connection));
                        let own = initial_ending
                            .as_ref()
                            .is_some_and(|e| mine.is_some() && e.session_key.as_ref() == mine);
                        (exists, own)
                    });
                    if let Some(ending) = initial_ending {
                        return Err(ended_error(*id, ending.kind, ending.reason, own_ending));
                    }
                    if exists_now {
                        return Err(ControlError::not_found(format!(
                            "display {id} was not active when this request arrived"
                        )));
                    }
                }
            }
        }
    }
    if !matches!(method, "createDisplay" | "useDisplay")
        && !method.starts_with("debug")
        && let Some(id) = p.int("displayId")
    {
        let id = id as DisplayId;
        usable(&core, connection, &p, id, method, cx)?;
        if let Some(op) = agent_screen_model::display_policy::ControlOp::from_method(method)
            && let Some(kind) = core.read_with(cx, |c, _| c.displays.get(id).map(|d| d.kind))
            && let Err(reason) = agent_screen_model::display_policy::admit(kind, op)
        {
            return Err(ControlError::invalid(reason));
        }
    }
    // A window an app makes right after the agent drives the display is
    // the agent's; the kept catches go by this.
    let acting = matches!(
        method,
        "click"
            | "mouseDown"
            | "mouseUp"
            | "move"
            | "drag"
            | "scroll"
            | "type"
            | "key"
            | "holdKey"
            | "elementAction"
            | "launchApp"
    )
    .then(|| p.int("displayId"))
    .flatten()
    .map(|id| id as DisplayId);
    let acting_user = acting.is_some_and(|id| is_user_display(&core, id, cx));
    // The same action again after input_pending: it waits on the queued front
    // request, or reads what came of it, and never sends input twice.
    if !acting_user
        && matches!(method, "elementAction" | "click" | "key" | "type")
        && let Some(id) = acting
    {
        let op = if method == "elementAction" {
            element_operation(&p)
        } else {
            super::front_queue::operation(method, &p)
        };
        if let Some(reply) = super::front_queue::rejoin(&core, connection, id, &op, &p, cx).await {
            return reply;
        }
    }
    if !acting_user && let Some(id) = acting {
        crate::mac::catch::agent_acted(id);
        if method != "launchApp" {
            watch_for_changes(&core, id, cx);
        }
        // A newer action of the agent replaces its queued front request
        // (ADR 0013); click, type and key do so as they go in.
        if matches!(
            method,
            "mouseDown" | "mouseUp" | "drag" | "scroll" | "holdKey" | "elementAction"
        ) {
            super::front_queue::replaced_by(&core, connection, id, cx);
        }
    }
    // A queued key or type checks no target: a window launched or placed
    // since could take it, so these replace the queued request too.
    if matches!(method, "launchApp" | "placeWindow")
        && let Some(id) = p.int("displayId")
        && !is_user_display(&core, id as DisplayId, cx)
    {
        super::front_queue::replaced_by(&core, connection, id as DisplayId, cx);
    }
    let refresh_acted = || {
        if !acting_user && let Some(id) = acting {
            crate::mac::catch::agent_acted(id);
        }
    };
    let result: Result<Value, ControlError> = match method {
        // App Notes (ADR 0037): Settings shows them, so a change redraws it.
        m if super::app_notes::handles(m) => {
            let (reply, changed) = super::app_notes::handle(m, &p)?;
            if changed {
                core.update(cx, |_, cx| cx.notify());
            }
            Ok(reply)
        }
        "useDisplay" => use_display(&core, connection, &p, cx).await,
        "createDisplay" => {
            let mut reply = create_display(&core, connection, &p, cx).await?;
            if let Some(id) = reply["displayId"].as_u64() {
                restore_turns(&core, id as DisplayId, &p, cx);
            }
            reply["autonomyMode"] = json!(crate::autonomy::mode().as_str());
            Ok(reply)
        }
        "recordStart" => {
            let id = display(&core, &p, true, cx)?;
            let label = core.read_with(cx, |c, _| {
                c.displays.get(id).map(|d| d.label()).unwrap_or_default()
            });
            // Reserve the recording slot synchronously on the main thread while
            // the display is verified live, so `end_display` running before the
            // background worker starts always cancels this start instead of
            // letting it record a Review Display or reused display ID.
            let ticket = crate::mac::recording::reserve(id).map_err(ControlError::failed)?;
            let (video, timeline, codec) = cx
                .background_executor()
                .spawn(async move { crate::mac::recording::start_reserved(ticket, &label) })
                .await
                .map_err(ControlError::failed)?;
            core.update(cx, |_, cx| cx.notify());
            Ok(
                json!({ "video": video, "timeline": timeline, "selectedCodec": codec,
                    "hardwareEncoderVerified": false,
                    "codecNote": if codec == "avc1" { "HEVC is unavailable; using H.264. Hardware encoder use has not been verified." } else { "Configured HEVC. Hardware encoder use has not been verified." }
                }),
            )
        }
        "recordStop" => {
            let id = display(&core, &p, false, cx)?;
            // Take the active recording synchronously on the main thread while
            // the display is validated, so a queued worker can never stop or
            // cancel a successor recording if `endDisplay` reuses the ID first.
            let pending = crate::mac::recording::take_for_stop(id)
                .ok_or_else(|| ControlError::invalid("the display isn't being recorded"))?;
            let done = cx
                .background_executor()
                .spawn(async move { pending.finish() })
                .await;
            core.update(cx, |_, cx| cx.notify());
            Ok(json!({
                "video": done.video,
                "timeline": done.timeline,
                "selectedCodec": done.codec,
                "hardwareEncoderVerified": false,
                "seconds": (done.seconds * 10.0).round() / 10.0,
                "actions": done.actions,
                "problem": done.problem,
                "sound": {
                    "apps": done.heard,
                    "leftOut": done.left_out,
                    "problem": done.sound_problem,
                },
            }))
        }
        "inputQueue" => input_queue_action(&core, connection, &p, cx).await,
        "endDisplay" => {
            let id = display(&core, &p, false, cx)?;
            let binding = display_binding(&core, id, cx);
            if binding.kind == crate::model::DisplayKind::User {
                core.update(cx, |core, cx| {
                    if core
                        .displays
                        .get(id)
                        .is_some_and(|d| d.lifetime == binding.lifetime && d.is_user_display())
                    {
                        core.end(id, EndReason::Finished, cx);
                    }
                });
                return reply(json!({
                    "ended": true,
                    "displayKind": "user",
                    "note": "Detached from the user's screen. No window was closed or moved.",
                }));
            }
            let pre = core.read_with(cx, |core, _| {
                let d = core.displays.get(id)?;
                if d.lifetime != binding.lifetime
                    || !d.is_virtual()
                    || d.is_ended()
                    || binding
                        .session
                        .as_deref()
                        .is_some_and(|s| d.session() != Some(s))
                {
                    return None;
                }
                let not_its: std::collections::HashSet<u32> =
                    d.returned.iter().chain(d.given.iter()).copied().collect();
                let recorded: Vec<_> = d.records.values().map(|r| r.target).collect();
                Some((recorded, not_its))
            });
            let Some((recorded, pre_not_its)) = pre else {
                let reason = core
                    .read_with(cx, |c, _| c.displays.ended_reason(id))
                    .unwrap_or(EndReason::Finished);
                return Err(ended_error(
                    id,
                    crate::model::DisplayKind::Virtual,
                    reason,
                    true,
                ));
            };
            let scale = display_scale(&core, id, cx);
            let (shown, away) = off(cx, move || {
                let shown = windows::on_display(id);
                let ids = shown.iter().map(|w| w.target.window_id).collect();
                let away = windows::held_off_screen(id, &recorded, &ids, &pre_not_its);
                (shown, away)
            })
            .await;
            let snapshot = core.update(cx, |core, cx| {
                let d = core.displays.get(id)?;
                if d.lifetime != binding.lifetime
                    || !d.is_virtual()
                    || d.is_ended()
                    || binding
                        .session
                        .as_deref()
                        .is_some_and(|s| d.session() != Some(s))
                {
                    return None;
                }
                let not_its: std::collections::HashSet<u32> =
                    d.returned.iter().chain(d.given.iter()).copied().collect();
                let records = d.records.clone();
                let started = d.started.clone();
                core.end(id, EndReason::Finished, cx);
                Some((records, started, not_its))
            });
            let Some((records, started, not_its)) = snapshot else {
                let reason = core
                    .read_with(cx, |c, _| c.displays.ended_reason(id))
                    .unwrap_or(EndReason::Finished);
                return Err(ended_error(
                    id,
                    crate::model::DisplayKind::Virtual,
                    reason,
                    true,
                ));
            };
            let away_json = away.iter().filter_map(|(w, p)| {
                if not_its.contains(&w.target.window_id) {
                    return None;
                }
                let mut json = w.off_screen_json(p.off_screen()?);
                let record = records.get(&w.target.window_id);
                let unrecorded = if started.contains(&w.target.pid) {
                    "launched"
                } else {
                    "unknown"
                };
                json["origin"] = json!(record.map_or(unrecorded, |r| r.origin.as_str()));
                json["disposition"] =
                    json!(record.and_then(|r| r.disposition).map(Disposition::as_str));
                Some(json)
            });
            let list: Vec<Value> = shown
                .iter()
                .filter(|w| !not_its.contains(&w.target.window_id))
                .map(|w| {
                    let mut json = w.display_json(scale);
                    let record = records.get(&w.target.window_id);
                    let unrecorded = if started.contains(&w.target.pid) {
                        "launched"
                    } else {
                        "unknown"
                    };
                    json["origin"] = json!(record.map_or(unrecorded, |r| r.origin.as_str()));
                    json["disposition"] =
                        json!(record.and_then(|r| r.disposition).map(Disposition::as_str));
                    json
                })
                .chain(away_json)
                .collect();
            Ok(json!({
                "ended": true,
                "displayKind": "virtual",
                "windows": list,
            }))
        }
        "settle" => {
            let id = display(&core, &p, false, cx)?;
            let size = core
                .read_with(cx, |c, _| c.displays.get(id).map(|d| (d.width, d.height)))
                .unwrap_or(DEFAULT_SIZE);
            settle_display(&core, id, size, cx).await;
            // computer's screenshot: false still hears of windows that
            // strayed or were given away, as a screenshot would. Only when
            // asked: the news is told once, and other callers read it later.
            let mut result = json!({});
            if p.flag("news") {
                add_strayed(&core, id, &mut result, cx);
                add_popup_note(id, &mut result);
            }
            Ok(result)
        }
        "screenshot" => {
            let id = display(&core, &p, false, cx)?;
            let binding = display_binding(&core, id, cx);
            let size = display_size(&core, id, cx);
            let format = if p.string("format").as_deref() == Some("png") {
                Format::Png
            } else {
                Format::Jpeg
            };
            if p.flag("settle") {
                settle_display(&core, id, size, cx).await;
            }
            if binding.kind == crate::model::DisplayKind::User {
                live_user_display_guard(&core, &binding, cx)?;
            }
            // Within the image budget the agent reads coordinates in, and
            // `global` maps them back with the same scale.
            let scale = shot_scale(size);
            let pixels = ((size.0 * scale).round(), (size.1 * scale).round());
            // A zoom: a region of the screenshot, in its pixels, captured
            // at up to twice the display's points for detail.
            let region = match p.0.get("region").and_then(Value::as_array) {
                Some(r) => {
                    let n: Vec<f64> = r.iter().filter_map(Value::as_f64).collect();
                    let [x0, y0, x1, y1] = n[..] else {
                        return Err(ControlError::invalid("region is [x0, y0, x1, y1]"));
                    };
                    // The screenshot's own size, rounded the same way.
                    let (w, h) = pixels;
                    if !(0.0 <= x0 && x0 < x1 && x1 <= w && 0.0 <= y0 && y0 < y1 && y1 <= h) {
                        return Err(ControlError::invalid(format!(
                            "region must lie within the {}×{} screenshot, x0 < x1 and y0 < y1",
                            w as i64, h as i64
                        )));
                    }
                    Some(Rect::new(
                        x0 / scale,
                        y0 / scale,
                        (x1 - x0) / scale,
                        (y1 - y0) / scale,
                    ))
                }
                None => None,
            };
            let pixels = match region {
                Some(r) => {
                    let zoom = (2.0f64).min(1568.0 / r.width.max(r.height));
                    ((r.width * zoom).round(), (r.height * zoom).round())
                }
                None => pixels,
            };
            let (shot, listed) = cx
                .background_executor()
                .spawn(async move {
                    // The pop-ups the picture shows and the windows a
                    // press can reach, read as it is taken.
                    let listed = (windows::menus_on(id), crate::mac::input::reachable_listed());
                    let shot = screenshot::display(id, pixels, format, region)?;
                    Ok::<_, String>((encode_shot(shot), listed))
                })
                .await
                .map_err(ControlError::failed)?;
            if binding.kind == crate::model::DisplayKind::User {
                live_user_display_guard(&core, &binding, cx)?;
            }
            SHOT.with(|s| s.borrow_mut().insert(id, listed));
            let mut result = shot.into_json();
            result["scale"] = json!(scale);
            add_strayed(&core, id, &mut result, cx);
            add_popup_note(id, &mut result);
            Ok(result)
        }
        "click" => {
            let first = finish_arm(click_action(&core, connection, &p, cx).await, refresh_acted);
            return super::front_queue::queue_if_blocked(
                &core, connection, method, &p, first, None, cx,
            )
            .await;
        }
        "move" => {
            let (id, point) = target(&core, &p, cx).await?;
            let binding = display_binding(&core, id, cx);
            if binding.kind == crate::model::DisplayKind::User {
                live_user_display_guard(&core, &binding, cx)?;
                let modifiers = modifiers(&p)?;
                let target_pid = hit_user_display_at(point, cx).await?;
                let area = cg::display_bounds(id);
                let (x, y) = real_click::display_point(point, area);
                return queued_direct_input(
                    &core,
                    connection,
                    &binding,
                    &p,
                    format!("direct-move:{id}:{x}:{y}:{}", modifier_bits(modifiers)),
                    format!("Move pointer to ({x}, {y}) on the user's screen"),
                    target_pid,
                    crate::input_queue::DirectAction::Move {
                        at: point,
                        flags: crate::mac::input::flags(modifiers).0,
                    },
                    cx,
                )
                .await;
            }
            if let Some(grab) = GRAB.with(|g| g.borrow().get(&id).copied()) {
                show_pointer(&core, id, point, false, cx);
                drag_to(grab, point, cx).await;
                return reply(json!({}));
            }
            match HOLDS.with(|h| h.borrow_mut().remove(&id)) {
                Some(Hold::Pipe(drag)) => {
                    let generation = live_generation(&core, id, cx);
                    if forwarder_stopped(&core, id, cx) {
                        off(cx, move || drag.cancel()).await;
                        return Err(ControlError::takeover(format!(
                            "the user took over display {id}, which let go of the button where it was. Call wait_for_control to wait until they hand it back."
                        )));
                    }
                    show_pointer(&core, id, point, false, cx);
                    let mut drag = drag;
                    let (drag, moved) = off(cx, move || {
                        let moved = drag.move_to(point);
                        (drag, moved)
                    })
                    .await;
                    if let Err(e) = moved {
                        off(cx, move || drag.cancel()).await;
                        return Err(ControlError::failed(format!(
                            "the move didn't reach the page, so the button was let go: {e}"
                        )));
                    }
                    if let Err(err) = ensure_still_acting(
                        &core,
                        id,
                        generation,
                        "during the move; the button was let go",
                        cx,
                    ) {
                        off(cx, move || drag.cancel()).await;
                        return Err(err);
                    }
                    HOLDS.with(|h| h.borrow_mut().insert(id, Hold::Pipe(drag)));
                    return reply(json!({}));
                }
                None => {}
            }
            guard_agent_point(&core, id, point, cx).await?;
            show_pointer(&core, id, point, false, cx)
                .move_to(point)
                .await;
            Ok(json!({}))
        }
        "drag" => {
            return finish_arm(drag_action(&core, connection, &p, cx).await, refresh_acted);
        }
        "mouseDown" | "mouseUp" => {
            return finish_arm(
                mouse_button_action(&core, connection, method == "mouseDown", &p, cx).await,
                refresh_acted,
            );
        }
        "cursorPosition" => {
            let id = display(&core, &p, false, cx)?;
            let binding = display_binding(&core, id, cx);
            if binding.kind == crate::model::DisplayKind::User {
                live_user_display_guard(&core, &binding, cx)?;
                let bounds = cg::display_bounds(id);
                let scale = shot_scale((bounds.width, bounds.height));
                let pos = off(cx, crate::mac::real_input::cursor_location).await;
                live_user_display_guard(&core, &binding, cx)?;
                return reply(
                    match pos.and_then(|pt| {
                        agent_screen_model::direct_input::map_cursor_to_display(pt, bounds, scale)
                    }) {
                        Some((x, y)) => json!({
                            "x": x.round(),
                            "y": y.round(),
                            "onDisplay": true,
                        }),
                        None => json!({
                            "onDisplay": false,
                            "note": "Cursor is currently on another screen.",
                        }),
                    },
                );
            }
            let (size, pointer) = core.read_with(cx, |c, _| {
                let d = c.displays.get(id);
                (
                    d.map(|d| (d.width, d.height)).unwrap_or(DEFAULT_SIZE),
                    d.and_then(|d| d.pointer).map(|p| (p.x, p.y)),
                )
            });
            let scale = shot_scale(size);
            Ok(match pointer {
                Some((x, y)) => json!({ "x": (x * scale).round(), "y": (y * scale).round() }),
                None => json!({}),
            })
        }
        "scroll" => {
            let (id, point) = target(&core, &p, cx).await?;
            let delta = (
                p.number("deltaX").unwrap_or(0.0),
                p.number("deltaY").unwrap_or(0.0),
            );
            let modifiers = modifiers(&p)?;
            let binding = display_binding(&core, id, cx);
            if binding.kind == crate::model::DisplayKind::User {
                live_user_display_guard(&core, &binding, cx)?;
                let target_pid = hit_user_display_at(point, cx).await?;
                let area = cg::display_bounds(id);
                let (x, y) = real_click::display_point(point, area);
                return queued_direct_input(
                    &core,
                    connection,
                    &binding,
                    &p,
                    format!(
                        "direct-scroll:{id}:{x}:{y}:{}:{}:{}",
                        delta.0.round() as i64,
                        delta.1.round() as i64,
                        modifier_bits(modifiers)
                    ),
                    format!("Scroll at ({x}, {y}) on the user's screen"),
                    target_pid,
                    crate::input_queue::DirectAction::Scroll {
                        at: point,
                        delta,
                        flags: crate::mac::input::flags(modifiers).0,
                    },
                    cx,
                )
                .await;
            }
            guard_agent_point(&core, id, point, cx).await?;
            let forwarder = show_pointer(&core, id, point, false, cx);
            forwarder.wheel(point, delta, modifiers).await;
            if let Some(busy) = app_busy(&core, &forwarder, cx).await {
                return Err(busy);
            }
            Ok(json!({}))
        }
        "type" => {
            let first = finish_arm(type_action(&core, connection, &p, cx).await, refresh_acted);
            return super::front_queue::queue_if_blocked(
                &core, connection, method, &p, first, None, cx,
            )
            .await;
        }
        "key" => {
            let first = finish_arm(key_action(&core, connection, &p, cx).await, refresh_acted);
            return super::front_queue::queue_if_blocked(
                &core, connection, method, &p, first, None, cx,
            )
            .await;
        }
        "holdKey" => {
            let id = input_display(&core, &p, cx).await?;
            let keys = p
                .string("keys")
                .ok_or_else(|| ControlError::invalid("keys is required"))?;
            let chord = KeyChord::parse(&keys).map_err(|e| ControlError::invalid(e.to_string()))?;
            let binding = display_binding(&core, id, cx);
            if binding.kind == crate::model::DisplayKind::User {
                live_user_display_guard(&core, &binding, cx)?;
                let seconds = p.number("seconds").unwrap_or(1.0);
                if !seconds.is_finite() || seconds <= 0.0 {
                    return Err(ControlError::invalid(
                        "duration must be between 1 ms and 10000 ms",
                    ));
                }
                let raw_ms = (seconds * 1000.0).round() as u64;
                let duration_ms =
                    agent_screen_model::direct_input::validate_hold_duration_ms(raw_ms)
                        .map_err(ControlError::invalid)?;
                let target_pid = direct_keyboard_target_pid(cx).await?;
                return queued_direct_input(
                    &core,
                    connection,
                    &binding,
                    &p,
                    format!("direct-hold-key:{id}:{keys}:{duration_ms}"),
                    format!("Hold {keys} for {duration_ms} ms on the user's screen"),
                    target_pid,
                    crate::input_queue::DirectAction::HoldKey {
                        chord,
                        duration_ms,
                        label: keys,
                    },
                    cx,
                )
                .await;
            }
            let held =
                Duration::from_secs_f64(p.number("seconds").unwrap_or(1.0).clamp(0.05, 10.0));
            let forwarder = core.update(cx, |c, _| c.forwarder(id));
            let within = cg::display_bounds(id);
            // The app's turn from the press to the release (ADR 0030).
            let _turn = keys_turn(&core, id, &forwarder, within, cx).await?;
            if let Err(e) = keys_allowed(&core, id, &forwarder, within, cx).await {
                forwarder.keys_done().await;
                return Err(e);
            }
            let Some(pressed) = forwarder.chord(chord, true, within).await else {
                let e = if forwarder.agent_stopped() {
                    stopped_input(id, "the held keys", false)
                } else {
                    keys_refused(&core, &forwarder, id, cx).await
                };
                forwarder.keys_done().await;
                return Err(e);
            };
            // Let go at once if the user takes over: their keys would come
            // out with the agent's modifier held.
            let until = std::time::Instant::now() + held;
            while std::time::Instant::now() < until && !forwarder.agent_stopped() {
                cx.background_executor()
                    .timer(Duration::from_millis(50).min(until - std::time::Instant::now()))
                    .await;
            }
            // Released where it was pressed, wherever keys go now.
            forwarder.release_chord(chord, pressed).await;
            forwarder.keys_done().await;
            if forwarder.agent_stopped() {
                return Err(ControlError::takeover(format!(
                    "the user took over display {id}, so the keys were released early. Call wait_for_control to wait until they hand it back."
                )));
            }
            Ok(json!({}))
        }
        "listWindows" if p.flag("strays") => {
            let id = display(&core, &p, false, cx)?;
            let binding = display_binding(&core, id, cx);
            if binding.kind == crate::model::DisplayKind::User {
                live_user_display_guard(&core, &binding, cx)?;
                return reply(json!({ "windows": [] }));
            }
            let list: Vec<Value> = strays(&core, id, cx)
                .await
                .iter()
                .map(|w| w.json())
                .collect();
            Ok(json!({ "windows": list }))
        }
        "listWindows" => {
            let id = display(&core, &p, false, cx)?;
            let binding = display_binding(&core, id, cx);
            if binding.kind == crate::model::DisplayKind::User {
                live_user_display_guard(&core, &binding, cx)?;
                let scale = display_scale(&core, id, cx);
                let shown = off(cx, move || windows::on_user_display(id)).await;
                live_user_display_guard(&core, &binding, cx)?;
                let list: Vec<Value> = shown
                    .iter()
                    .map(|w| {
                        let mut json = w.display_json(scale);
                        if agent_screen_model::alerts::is_system_window(
                            app::bundle_id(w.target.pid).as_deref(),
                            &w.app,
                        ) {
                            json["systemDialog"] = json!(true);
                        }
                        json
                    })
                    .collect();
                return reply(json!({
                    "windows": list,
                    "scale": scale,
                    "displayKind": "user",
                    "autonomyMode": crate::autonomy::mode().as_str(),
                }));
            }
            let (records, started, not_its) = core.read_with(cx, |c, _| {
                c.displays
                    .get(id)
                    .map(|d| {
                        // Windows the user took back or gave away: never
                        // listed as the display's, wherever they are.
                        let not_its: std::collections::HashSet<u32> =
                            d.returned.iter().chain(d.given.iter()).copied().collect();
                        (d.records.clone(), d.started.clone(), not_its)
                    })
                    .unwrap_or_default()
            });
            let scale = display_scale(&core, id, cx);
            // The display's windows that show nowhere now stay listed, with
            // why: minimized, their app hidden, or on another Space.
            let recorded: Vec<_> = records.values().map(|r| r.target).collect();
            let recorded_ids: std::collections::HashSet<u32> = records.keys().copied().collect();
            let (shown, away, system) = off(cx, move || {
                let shown = windows::on_display(id);
                let ids = shown.iter().map(|w| w.target.window_id).collect();
                let away = windows::held_off_screen(id, &recorded, &ids, &not_its);
                // Windows no one placed here that belong to macOS itself,
                // as a crash report that opened on the display (#342).
                let system: std::collections::HashSet<u32> = shown
                    .iter()
                    .filter(|w| !recorded_ids.contains(&w.target.window_id))
                    .filter(|w| {
                        agent_screen_model::alerts::is_system_window(
                            app::bundle_id(w.target.pid).as_deref(),
                            &w.app,
                        )
                    })
                    .map(|w| w.target.window_id)
                    .collect();
                (shown, away, system)
            })
            .await;
            let advice: Vec<String> = away
                .iter()
                .filter_map(|(w, p)| p.advice(w.target.window_id as i64, id))
                .map(|advice| format!("{advice}."))
                .collect();
            let away_json = away.iter().filter_map(|(w, p)| {
                let mut json = w.off_screen_json(p.off_screen()?);
                let record = records.get(&w.target.window_id);
                let unrecorded = if started.contains(&w.target.pid) {
                    "launched"
                } else {
                    "unknown"
                };
                json["origin"] = json!(record.map_or(unrecorded, |r| r.origin.as_str()));
                json["disposition"] =
                    json!(record.and_then(|r| r.disposition).map(Disposition::as_str));
                Some(json)
            });
            // A turn other than `use` on the window's row (ADR 0030).
            let turns: std::collections::HashMap<u32, &'static str> = core.read_with(cx, |c, _| {
                c.displays
                    .turns
                    .slots()
                    .filter(|(_, s)| s.holder == id && s.turn != window_turn::Turn::Use)
                    .map(|(&w, s)| (w, s.turn.as_str()))
                    .collect()
            });
            let list: Vec<Value> = shown
                .iter()
                .map(|w| {
                    let mut json = w.display_json(scale);
                    if let Some(turn) = turns.get(&w.target.window_id) {
                        json["turn"] = json!(turn);
                    }
                    let record = records.get(&w.target.window_id);
                    // A further window of an app the agent started, which its
                    // catch moved here, is as launched as the first.
                    let unrecorded = if started.contains(&w.target.pid) {
                        "launched"
                    } else {
                        "unknown"
                    };
                    json["origin"] = json!(record.map_or(unrecorded, |r| r.origin.as_str()));
                    json["disposition"] =
                        json!(record.and_then(|r| r.disposition).map(Disposition::as_str));
                    if system.contains(&w.target.window_id) && !started.contains(&w.target.pid) {
                        json["systemDialog"] = json!(true);
                    }
                    json
                })
                .chain(away_json)
                .collect();
            let system_notes: Vec<String> = shown
                .iter()
                .filter(|w| {
                    system.contains(&w.target.window_id) && !started.contains(&w.target.pid)
                })
                .map(|w| {
                    agent_screen_model::placement::system_window_note(w.target.window_id, &w.app)
                })
                .collect();
            let mut reply = json!({
                "windows": list,
                "scale": scale,
                "autonomyMode": crate::autonomy::mode().as_str(),
            });
            // list_windows shows the reply as it is: the note says it.
            let mut notes = Vec::new();
            notes.extend(advice);
            notes.extend(system_notes);
            if !notes.is_empty() {
                reply["note"] = json!(notes.join(" "));
            }
            Ok(reply)
        }
        "setDisposition" => {
            let id = display(&core, &p, true, cx)?;
            // Only a turn or purpose: `handle` applies it as the call ends (ADR 0030, #412).
            if !p.0.contains_key("disposition") {
                if super::turn::turn_arg(p.0)?.is_none() && super::turn::purpose_arg(p.0)?.is_none()
                {
                    return Err(ControlError::invalid(
                        "disposition, turn, or purpose is required",
                    ));
                }
                return Ok(Map::new());
            }
            let wanted = p.int("windowId");
            let window = off(cx, move || {
                let w = wanted?;
                windows::on_display(id)
                    .into_iter()
                    .find(|x| x.target.window_id as i64 == w)
            })
            .await
            .ok_or_else(|| {
                ControlError::not_found(format!(
                    "no window with that id on display {id}; call list_windows for its windows"
                ))
            })?;
            let disposition = p
                .string("disposition")
                .and_then(|d| Disposition::parse(&d))
                .ok_or_else(|| ControlError::invalid("disposition must be keep or close"))?;
            let handed_over = core.update(cx, |c, cx| {
                let d = c.displays.get_mut(id)?;
                d.set_disposition(window.target, disposition);
                cx.notify();
                Some(d.records[&window.target.window_id].origin == Origin::HandedOver)
            });
            Ok(json!({ "handedOver": handed_over.unwrap_or(false) }))
        }
        "placeWindow" => {
            let mut reply = place_window_action(&core, &p, cx).await?;
            add_app_note_placed(&mut reply, cx).await;
            return Ok(reply);
        }
        "windowState" => window_state_action(&core, &p, cx).await,
        "waitForChange" => wait_for_change(&core, connection, &p, cx).await,
        "cancelWaitForChange" => {
            let wait = p
                .int("waitId")
                .ok_or_else(|| ControlError::invalid("waitId is required"))?;
            cancel_wait((connection, wait as u64));
            Ok(json!({ "cancelled": true }))
        }
        "elementAction" => {
            return finish_arm(
                element_action(&core, connection, &p, cx).await,
                refresh_acted,
            );
        }
        "launchApp" => {
            let id = input_display(&core, &p, cx).await?;
            let name = p
                .string("app")
                .ok_or_else(|| ControlError::invalid("app is required"))?;
            let target = p.string("open").map(|t| open_target(&t)).transpose()?;
            let start = Start::parse(&p)?;
            let launched = launch(&core, id, &name, target.as_deref(), &start, cx).await?;
            // The window's App Note (ADR 0037), shown once per session.
            let window_pid = launched.window.as_ref().map(|w| w.target.pid);
            let bundle = match window_pid {
                Some(pid) => off(cx, move || app::bundle_id(pid)).await,
                None => None,
            };
            let mut reply = match launched.window {
                Some(w) => json!({
                    "window": in_shot(w.json(), display_scale(&core, id, cx)),
                    "wasRunning": launched.was_running,
                    "reason": launched.reason,
                }),
                None => json!({ "wasRunning": launched.was_running, "reason": launched.reason }),
            };
            if launched.shared {
                reply["shared"] = json!(true);
            }
            if !launched.windows_on.is_empty() {
                reply["windowsOn"] = launched
                    .windows_on
                    .iter()
                    .map(|(label, holder)| json!({ "display": label, "holder": holder.tag() }))
                    .collect();
            }
            if let Some(bundle) = &bundle {
                reply["bundleId"] = json!(bundle);
            }
            if let Some(note) = crate::app_notes::reply_value(bundle.as_deref()) {
                reply["appNote"] = note;
            }
            if let Some(turn) = &launched.turns {
                reply["turns"] = window_turn::value(std::slice::from_ref(turn));
            }
            // The app this display started, which the MCP server hands to
            // the session's next display if this app quits.
            if let Some(pid) = launched.pid.filter(|pid| {
                core.read_with(cx, |c, _| {
                    c.displays.get(id).is_some_and(|d| d.started.contains(pid))
                })
            }) {
                reply["pid"] = json!(pid);
            }
            Ok(reply)
        }
        // What only the app knows for an agent's bug report (ADR 0024):
        // the setting, the macOS version, whether AeroSpace runs, the
        // titles of windows on the session's displays and their Display
        // Labels' task titles, which the report removes, and the display
        // log's lines about them.
        "reportContext" => {
            let key = p.string("sessionKey").unwrap_or_default();
            let (ids, labels) = core.read_with(cx, |c, _| {
                let ids = c.displays.of_session(&key);
                let labels: Vec<String> = ids
                    .iter()
                    .filter_map(|&id| c.displays.get(id))
                    .filter_map(|d| d.owner.as_ref().map(|o| o.title.clone()))
                    .collect();
                (ids, labels)
            });
            let shell = crate::ui::shell::current().ok_or_else(|| ControlError::failed("no UI"))?;
            let (automatic, consent, aerospace) = shell
                .update(cx, |shell, _| {
                    (
                        shell.reports.automatic,
                        shell.reports.consent,
                        shell.aerospace_running(),
                    )
                })
                .map_err(|e| ControlError::failed(e.to_string()))?;
            let (titles, log, (name, who)) = cx
                .background_executor()
                .spawn(async move {
                    let titles: Vec<String> = ids
                        .iter()
                        .flat_map(|&id| crate::mac::windows::on_display(id))
                        .map(|w| w.title)
                        .filter(|t| !t.is_empty())
                        .collect();
                    (
                        titles,
                        crate::lifecycle::lines_about(&ids, 30),
                        crate::reports::who(),
                    )
                })
                .await;
            // The app's own build: what the user updates. The client's
            // process may be older.
            let build = agent_screen_mcp::diagnostics::build_identity(env!("CARGO_PKG_VERSION"));
            Ok(json!({
                "automatic": automatic,
                "consent": consent,
                "version": build.package_version,
                "revision": build.git_revision,
                "dirty": build.dirty,
                "macos": crate::reports::macos_version(),
                "aerospace": aerospace,
                "titles": titles,
                "private": labels.into_iter().chain(who).collect::<Vec<_>>(),
                "name": name,
                "log": log,
            }))
        }
        // An agent's redacted bug report, for the menu bar (ADR 0024). It
        // opens nothing: the report waits on the card for the user's click,
        // and only a relay report may go out at once, after the user agreed
        // to that on a card that said so.
        "fileReport" => {
            use agent_screen_model::report::{self as model, Filed, Via};
            let prefix = format!(
                "https://github.com/{}/issues/new?template={}&",
                model::REPO,
                model::TEMPLATE
            );
            let filing = model::Filing {
                agent: p.string("agent").unwrap_or_else(|| "An agent".into()),
                title: p
                    .string("title")
                    .ok_or_else(|| ControlError::invalid("title is required"))?,
                fingerprint: p.string("fingerprint").unwrap_or_default(),
                url: p
                    .string("url")
                    .filter(|u| u.starts_with(&prefix) && u.len() <= model::MAX_URL)
                    .ok_or_else(|| {
                        ControlError::invalid(format!("url must start with {prefix}"))
                    })?,
                body: p
                    .string("body")
                    .unwrap_or_default()
                    .chars()
                    .take(20_000)
                    .collect(),
            };
            let via = match p.string("via").as_deref() {
                Some("relay") => Via::Relay,
                _ => Via::Form,
            };
            let shell = crate::ui::shell::current().ok_or_else(|| ControlError::failed("no UI"))?;
            let filed = shell
                .update(cx, |shell, cx| shell.file_report(filing, via, cx))
                .map_err(|e| ControlError::failed(e.to_string()))?;
            Ok(match filed {
                Filed::Off => json!({ "status": "off" }),
                Filed::Send => json!({ "status": "send" }),
                Filed::Waiting(id) => json!({ "status": "waiting", "report": id }),
                Filed::Again(earlier) => json!({ "status": "again", "url": earlier.url }),
                Filed::TooMany => json!({ "status": "too_many" }),
            })
        }
        // `AgentScreen permissions reset`, confirmed in Terminal. Any local
        // process can reach this socket, so the app asks again in Settings
        // (Reset & Reopen runs it) unless test hooks are on; a request
        // without the Terminal's confirmation is refused. Checked first,
        // as Settings' own reset is: a copy without Agent Screen's bundle
        // id never gets this far.
        "resetPermissions" => {
            use agent_screen_model::tcc_reset::{SocketReset, socket_reset};
            let confirmed = p.0.get("confirmed").and_then(Value::as_bool) == Some(true);
            let script = crate::mac::permissions::reset_script().map_err(ControlError::failed)?;
            let skip_settings = agent_screen_model::debug_gate::allow_socket_reset(
                cfg!(debug_assertions),
                agent_screen_mcp::endpoint::instance().as_deref(),
            );
            match socket_reset(confirmed, skip_settings) {
                SocketReset::Refuse => {
                    return Err(ControlError::invalid(
                        "resetPermissions needs the user's confirmation",
                    ));
                }
                SocketReset::Ask => {
                    if let Some(shell) = crate::ui::shell::current() {
                        let _ = shell.update(cx, |shell, cx| shell.ask_reset_in_settings(cx));
                    }
                    Ok(json!({ "status": "confirm" }))
                }
                SocketReset::Run => {
                    let steps = script.steps.clone();
                    cx.spawn(async move |cx| {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(100))
                            .await;
                        match crate::mac::permissions::spawn_reset_and_clear(&script) {
                            Ok(()) => cx.update(|cx| cx.quit()),
                            Err(error) => log::warn!("reset permissions: {error}"),
                        }
                    })
                    .detach();
                    Ok(json!({ "status": "resetting", "pid": std::process::id(), "steps": steps }))
                }
            }
        }
        // The MCP server of an agent session listed the tools.
        "agentReady" => {
            // Stored and logged in English; `shell::shown_client` says it
            // in the UI's language.
            let client = p
                .string("client")
                .unwrap_or_else(|| crate::ui::shell::UNNAMED_CLIENT.into());
            if let Some(shell) = crate::ui::shell::current() {
                let _ = shell.update(cx, |shell, cx| shell.agent_ready(client, cx));
            }
            Ok(json!({}))
        }
        "requestHelp" => {
            let id = display(&core, &p, true, cx)?;
            let reason = p
                .string("reason")
                .filter(|r| !r.is_empty())
                .ok_or_else(|| ControlError::invalid("reason is required"))?;
            let steps = match p.0.get("steps") {
                None | Some(Value::Null) => Vec::new(),
                Some(Value::Array(items)) => items
                    .iter()
                    .map(|v| {
                        v.as_str()
                            .map(String::from)
                            .ok_or_else(|| ControlError::invalid("steps are strings"))
                    })
                    .collect::<Result<_, _>>()?,
                Some(_) => return Err(ControlError::invalid("steps is a list of strings")),
            };
            let steps =
                agent_screen_model::model::help_steps(steps).map_err(ControlError::invalid)?;
            // The asker's MCP server understands answers other than a
            // Takeover (ADR 0015). One built earlier doesn't say so.
            let answers = p.flag("answers");
            let asked = core.update(cx, |c, cx| {
                let asked = c.displays.request_help(id, reason, steps, answers);
                cx.notify();
                asked
            });
            Ok(match asked {
                Some(HelpAsked::Answered(woken)) => json!({ "answered": woken.to_json(false) }),
                Some(HelpAsked::Opened(request)) => json!({ "requestId": request }),
                None => json!({ "requestId": null }),
            })
        }
        "withdrawHelp" => {
            let id = display(&core, &p, false, cx)?;
            let withdrawn = core.update(cx, |c, cx| {
                let withdrawn = c.displays.withdraw_help(id);
                if withdrawn {
                    cx.notify();
                }
                withdrawn
            });
            Ok(json!({ "withdrawn": withdrawn }))
        }
        // The user answered the Help Request in the conversation, and the
        // agent relays their words: the request ends as Continue, as the
        // card's button ends it (ADR 0011, ADR 0015).
        "answerHelp" => {
            let id = display(&core, &p, true, cx)?;
            let words = p
                .string("userInstruction")
                .filter(|w| !w.trim().is_empty())
                .ok_or_else(|| ControlError::invalid("userInstruction is required"))?;
            core.update(cx, |c, cx| {
                c.answer(id, Kind::Help, None, Answer::Continue, cx)
                    .map_err(|why| ControlError::failed(why.message()))?;
                // The agent relayed it: its next wait needn't hear it.
                c.displays.forget_unheard(id);
                log::info!("display {id}: Help Request answered in the conversation");
                crate::mac::recording::note(
                    id,
                    json!({ "action": "helpAnswered", "by": "chat", "instruction": words }),
                );
                Ok::<_, ControlError>(())
            })?;
            Ok(json!({ "answered": true }))
        }
        // During a Takeover, ask the user to hand the display back. The
        // agent then waits with waitForControl.
        "requestControl" => {
            if let Some(words) = p.string("userInstruction") {
                let id = display(&core, &p, true, cx)?;
                return chat_control(&core, id, &words, p.string("control").as_deref(), cx)
                    .and_then(reply);
            }
            let id = display(&core, &p, false, cx)?;
            // The agent saw its step done after a Done Signal and ends the
            // Takeover itself (ADR 0027). Refused, it says why and asks
            // the user nothing.
            if let Some(why) = p.string("resume").filter(|r| !r.trim().is_empty()) {
                let signal = p
                    .int("signalId")
                    .and_then(|n| u64::try_from(n).ok())
                    .ok_or_else(|| ControlError::invalid("signalId is required with resume"))?;
                return resume_control(&core, id, signal, why, cx).and_then(reply);
            }
            let reason = p
                .string("reason")
                .filter(|r| !r.is_empty())
                .ok_or_else(|| ControlError::invalid("reason is required"))?;
            let asked = core.update(cx, |c, cx| {
                let asked = c.displays.request_control(id, reason);
                if asked == ControlAsk::Asked {
                    cx.notify();
                }
                asked
            });
            Ok(json!({
                "requested": asked != ControlAsk::NotNeeded,
                "alreadyAsked": asked == ControlAsk::AlreadyAsked,
            }))
        }
        "windowAccess" => window_access(&core, &p, cx).await,
        "withdrawControlRequest" => {
            let id = display(&core, &p, false, cx)?;
            let withdrawn = core.update(cx, |c, cx| {
                let withdrawn = c.displays.withdraw_control_request(id);
                if withdrawn {
                    cx.notify();
                }
                withdrawn
            });
            Ok(json!({ "withdrawn": withdrawn }))
        }
        "waitForControl" => {
            let id = display(&core, &p, false, cx)?;
            // The MCP server tells the agent when the user may be done
            // with a Takeover (ADR 0027). One built earlier doesn't know
            // that answer, and hears only the hand-back.
            let hearing = Hearing::new(
                std::time::Instant::now(),
                p.number("timeoutSeconds"),
                p.flag("doneSignals"),
            );
            let wait = core.update(cx, |c, _| c.displays.wait_for_control(id));
            // What still waits for the user, when the wait ends unanswered.
            let unanswered = |cx: &mut AsyncApp| {
                let open = core.read_with(cx, |c, _| c.displays.waiting_on(id));
                Woken::of(open, Resolution::TimedOut)
            };
            let mut done = None;
            let woken = match wait {
                Wait::Now(woken) => woken,
                // The model says what the wait does next (`wait_step`):
                // sleep, look at a Done Signal, or stop at its deadline.
                // The waiter stays in place all along, so an answer given
                // while it looks, a hand-back or a Keep, is the answer.
                Wait::Later(rx) => {
                    let mut rx = rx.fuse();
                    let answered = |woken: Result<Woken, _>| {
                        woken.unwrap_or(Woken::of(None, Resolution::Ended))
                    };
                    loop {
                        let step = core.read_with(cx, |c, _| {
                            c.displays
                                .wait_step(id, &hearing, std::time::Instant::now())
                        });
                        match step {
                            Step::TimedOut => break unanswered(cx),
                            Step::Sleep(span) => {
                                let sleep = FutureExt::fuse(cx.background_executor().timer(span));
                                futures::pin_mut!(sleep);
                                futures::select_biased! {
                                    woken = rx => break answered(woken),
                                    _ = sleep => {}
                                }
                            }
                            Step::Look(found) => {
                                let look = FutureExt::fuse(look_at(&core, id, cx));
                                let limit =
                                    FutureExt::fuse(cx.background_executor().timer(LOOK_LIMIT));
                                futures::pin_mut!(look, limit);
                                // A look that fails or takes too long
                                // still leaves the news.
                                let shot = futures::select_biased! {
                                    woken = rx => break answered(woken),
                                    shot = look => shot,
                                    _ = limit => None,
                                };
                                // Told only if it still stands: the user
                                // may have come back meanwhile.
                                let heard = core.update(cx, |c, _| {
                                    c.displays.hear_done_signal(
                                        id,
                                        found.id,
                                        std::time::Instant::now(),
                                    )
                                });
                                if let Some(signal) = heard {
                                    log::info!(
                                        "display {id}: a wait for control hears Done Signal {}: {}",
                                        signal.id,
                                        signal.signal.tag()
                                    );
                                    done = Some((signal, shot));
                                    break unanswered(cx);
                                }
                                log::info!(
                                    "display {id}: Done Signal {} was withdrawn while the wait looked",
                                    found.id
                                );
                            }
                        }
                    }
                }
            };
            // Ended because the user closed it: the agent should stop.
            let ended = (woken.resolution == Resolution::Ended)
                .then(|| core.read_with(cx, |c, _| c.displays.ended_reason(id)))
                .flatten();
            let closed = ended == Some(EndReason::ClosedByUser);
            // An MCP server built before resolutions reads these flags.
            let (help_open, control_asked) = core.read_with(cx, |c, _| {
                c.displays.get(id).map_or((false, false), |d| {
                    (
                        d.requests.is_open(Kind::Help) && !d.takeover,
                        d.requests.agent_asked_control(),
                    )
                })
            });
            // How long the user has left the mouse and keyboard alone while
            // they hold the display: done, they may only have missed the
            // hand-back, as after a passkey that ended in seconds.
            let idle = core
                .read_with(cx, |c, _| c.displays.get(id).is_some_and(|d| d.takeover))
                .then(|| crate::mac::ime::user_idle().floor() as u64);
            let mut out = woken.to_json(closed);
            if let Some(reason) = ended {
                let kind = core.read_with(cx, |c, _| {
                    c.displays
                        .get(id)
                        .map(|d| d.kind)
                        .or_else(|| c.displays.endings.get(id).map(|e| e.kind))
                        .unwrap_or(crate::model::DisplayKind::Virtual)
                });
                out["endedReason"] = json!(reason.tag());
                out["endedMessage"] = json!(agent_screen_model::ended::ended_message(
                    id, kind, reason, true
                ));
            }
            out["helpOpen"] = json!(help_open);
            out["controlAsked"] = json!(control_asked);
            out["userIdleSeconds"] = json!(idle);
            if let Some((done, shot)) = done {
                out["resolution"] = json!("userMayBeDone");
                out["signal"] = json!(done.signal.tag());
                out["signalId"] = json!(done.id);
                out["signalReason"] = json!(done.signal.reason());
                // The display as the wait saw it, for the agent to check
                // its step.
                if let Some(shot) = shot {
                    out["screenshot"] = shot;
                }
            }
            Ok(out)
        }
        other => match super::debug::handle(&core, connection, other, &p, cx).await {
            Some(result) => result,
            None => Err(ControlError::invalid(format!("unknown method {other}"))),
        },
    };
    refresh_acted();
    result.and_then(reply)
}

/// Outcome of an extracted `handle_one` arm: preserves the exact control flow
/// of inline arms with respect to `handle_one`'s trailing `agent_acted` refresh
/// (ADR 0007).
enum Arm {
    /// Arm completed via its tail expression; `handle_one` refreshes
    /// `agent_acted` before encoding the reply.
    Finish(Result<Value, ControlError>),
    /// Arm returned early (`return reply(...)`, `queued_click`, `queued_drag`,
    /// `pipe_drag`, `through_input_method`, `shared_app::...`); `handle_one`
    /// returns directly and skips the trailing `agent_acted` refresh.
    Early(Reply),
}

/// Run a queued click, key or type call again (`front_queue`).
pub(super) async fn replay(
    core: &Entity<Core>,
    connection: u64,
    method: &str,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Reply {
    let acted = p.int("displayId").map(|id| id as DisplayId);
    let refresh = || {
        if let Some(id) = acted {
            crate::mac::catch::agent_acted(id);
        }
    };
    match method {
        // Boxed: a click with real_input waits in the Input Queue too.
        "click" => finish_arm(
            Box::pin(click_action(core, connection, p, cx)).await,
            refresh,
        ),
        "type" => finish_arm(
            Box::pin(type_action(core, connection, p, cx)).await,
            refresh,
        ),
        "key" => finish_arm(Box::pin(key_action(core, connection, p, cx)).await, refresh),
        other => Err(ControlError::invalid(format!(
            "{other} can't wait in the queue"
        ))),
    }
}

fn finish_arm(arm: Result<Arm, ControlError>, on_finish: impl FnOnce()) -> Reply {
    match arm? {
        Arm::Finish(result) => {
            on_finish();
            result.and_then(reply)
        }
        Arm::Early(reply) => reply,
    }
}

async fn click_action(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Arm, ControlError> {
    let (id, point) = target(core, p, cx).await?;
    let initial = core.read_with(cx, |c, _| c.displays.get(id).map(|d| (d.kind, d.lifetime)));
    let ensure_same_live = |cx: &AsyncApp| -> Result<(), ControlError> {
        core.read_with(cx, |c, _| {
            if initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt)) {
                Ok(())
            } else {
                Err(ended_during_lifetime_in(c, id, initial))
            }
        })
    };
    let button =
        Button::parse(p.string("button").as_deref().unwrap_or("left")).ok_or_else(|| {
            ControlError::invalid(format!(
                "unknown button {}",
                p.string("button").unwrap_or_default()
            ))
        })?;
    let modifiers = modifiers(p)?;
    let count = p.int("count").unwrap_or(1);
    let binding = display_binding(core, id, cx);
    if binding.kind == crate::model::DisplayKind::User {
        live_user_display_guard(core, &binding, cx)?;
        let click = real_click::Click::new(real_click_button(button), count).ok_or_else(|| {
            ControlError::invalid(
                "a click on a physical display presses its button one to three times",
            )
        })?;
        let target_pid = hit_user_display_at(point, cx).await?;
        let area = cg::display_bounds(id);
        let (x, y) = real_click::display_point(point, area);
        let verb = match click.verb() {
            real_click::Verb::Click => "Click",
            real_click::Verb::DoubleClick => "Double-click",
            real_click::Verb::TripleClick => "Triple-click",
            real_click::Verb::RightClick => "Right-click",
            real_click::Verb::MiddleClick => "Middle-click",
        };
        return Ok(Arm::Early(
            queued_direct_input(
                core,
                connection,
                &binding,
                p,
                format!(
                    "direct-click:{id}:{x}:{y}:{:?}:{count}:{}",
                    click.button,
                    modifier_bits(modifiers)
                ),
                format!("{verb} at ({x}, {y}) on the user's screen"),
                target_pid,
                crate::input_queue::DirectAction::Click {
                    at: point,
                    click,
                    flags: crate::mac::input::flags(modifiers).0,
                },
                cx,
            )
            .await,
        ));
    }
    outside_menu_bar(id, point)?;
    let captured_forwarder = core.update(cx, |c, _| c.forwarder(id));
    // The pop-up the agent's screenshot showed at the point, if the click
    // is aimed at one: no press goes anywhere else (#348).
    let aim = aimed_popup(p);
    // The agent saw a background click have no effect and asks for
    // the user's pointer (ADR 0013, "Clicks"). Nothing goes out on
    // the background route meanwhile.
    if p.flag("realInput") {
        guard_agent_point(core, id, point, cx).await?;
        // The menu a real right click opens would close when the
        // user's front app comes back.
        // So would a Control-held left click's.
        let pressed = real_click_button(button);
        if real_click::opens_menu(pressed, modifiers.control) {
            return Err(ControlError::invalid(real_click::NO_MENU_CLICK));
        }
        let click = real_click::Click::new(pressed, count).ok_or_else(|| {
            ControlError::invalid(
                "a click with the user's pointer presses its button one to three times",
            )
        })?;
        return Ok(Arm::Early(
            queued_click(
                core, connection, id, initial, point, click, modifiers, aim, p, cx,
            )
            .await,
        ));
    }
    // Check foreign-display ownership and find the top window in one
    // window-list pass. A window of the user's front app, beside the
    // window they work in: a posted click would make it key and take
    // their typing (#110).
    guard_prompt_point(id, point, cx).await?;
    let checked = off(cx, move || crate::mac::input::click_check_at(id, point)).await;
    let hit_window = match checked {
        Err((target, owner_display)) => {
            return Err(foreign_point_error(core, id, target, owner_display, cx));
        }
        Ok(window) => window,
    };
    // The accessibility routes below press the window found here by
    // itself: for a click aimed at a pop-up, only while the pop-up is what
    // a press at the point hits. The posted press checks again as it goes
    // out.
    aimed_at(id, p, aim, point, cx).await?;
    // A queued element action's click: only to the element's own window,
    // found by the window that hosts what is at the point, as the queue
    // kept it and as the press checks it going out.
    let own = own_windows(p);
    let mut bound_to = None;
    if let Some(own) = &own {
        let host = off(cx, move || {
            crate::mac::input::host_at(point).map(|(w, _)| w)
        })
        .await;
        if !bound_click_reaches(host.map(|h| h.window_id), own) {
            return Err(ControlError::failed(
                "the element's window is no longer at its center, as when it moved or another window covers it, so the queued click was not sent. Take a screenshot and get_window_state before you act again",
            ));
        }
        bound_to = host;
    }
    // A bound click is checked against the user's focus by its host
    // window, so a hosted panel waits beside the user's window too.
    let front_target = match own {
        Some(_) => bound_to,
        None => hit_window.map(|(t, _)| t),
    };
    if let Some(target) = front_target {
        let plain = modifiers == Default::default();
        let left = button == Button::Left;
        let (front, focused) = shared_app::front(target, cx).await;
        // With focus unknown, only an app with a window on the
        // user's screens may have theirs focused.
        let shared = front
            .shared(front == Front::FocusUnknown && shared_app::user_window(target.pid, cx).await);
        match (front, focused) {
            (Front::OtherFocused, Some(focused)) => {
                ensure_same_live(cx)?;
                if captured_forwarder.agent_stopped() {
                    return Err(stopped_input(id, "the click", false));
                }
                // Keys go to this window from now on, as after a
                // click. The app is in front, so this sends no
                // focus record.
                let _ = show_pointer(core, id, point, true, cx);
                captured_forwarder.focus(target).await;
                ensure_same_live(cx)?;
                if captured_forwarder.agent_stopped() {
                    return Err(stopped_input(id, "the click", false));
                }
                let beside = Beside { target, focused };
                return Ok(Arm::Early(
                    shared_app::click(
                        core,
                        id,
                        initial,
                        point,
                        beside,
                        left,
                        count,
                        !plain,
                        &captured_forwarder,
                        cx,
                    )
                    .await
                    .and_then(reply),
                ));
            }
            // The user's window may have focus: no focus record,
            // and nothing posted (#110).
            _ if shared => {
                ensure_same_live(cx)?;
                if captured_forwarder.agent_stopped() {
                    return Err(stopped_input(id, "the click", false));
                }
                let _ = show_pointer(core, id, point, true, cx);
                return Ok(Arm::Early(
                    shared_app::click_unverified(
                        core,
                        id,
                        initial,
                        point,
                        target,
                        left,
                        count,
                        !plain,
                        &captured_forwarder,
                        cx,
                    )
                    .await
                    .and_then(reply),
                ));
            }
            _ => {}
        }
    }
    ensure_same_live(cx)?;
    if captured_forwarder.agent_stopped() {
        return Err(stopped_input(id, "the click", false));
    }
    let _ = show_pointer(core, id, point, true, cx);
    let forwarder = captured_forwarder;
    // A queued element click checks the user's focus again as it goes out.
    let check_front = own.is_some();
    // An app that shows its pop-ups only while in front closes the one
    // this click opens at once: watch for it, so the reply can say so
    // (ADR 0028).
    let watching = match hit_window {
        Some((window, _)) => {
            let before = off(cx, crate::mac::popups::before).await;
            Some(crate::mac::popups::watch(id, window.pid, before))
        }
        None => None,
    };
    let clicked = forwarder
        .click_in(
            point,
            button,
            count,
            modifiers,
            own,
            check_front,
            aim.map(|aim| aim.window),
        )
        .await;
    let (hit, stopped) = (clicked.hit, clicked.stopped);
    if let Some(watching) = watching {
        if hit.is_some() && !stopped && clicked.end() == ClickEnd::Sent {
            watching.sent();
        } else {
            watching.forget();
        }
    }
    if hit.is_none()
        && !stopped
        && let Some(busy) = app_busy(core, &forwarder, cx).await
    {
        return Err(busy);
    }
    // The pop-up closed between the first look and the press, as when the
    // grant that held its app in front ended: nothing went to the window
    // under it. After a first press landed on it, a double click's second
    // has nowhere to go, as on a Close button.
    if clicked.closed && hit.is_none() && !stopped {
        forget_shown(id);
        return Err(popup_closed(id, p));
    }
    if !stopped {
        match clicked.end() {
            // The user went back to their window of the app as the click
            // was about to go out: nothing was sent, and it waits again
            // (`front_queue`).
            ClickEnd::Wait => {
                if let Some(host) = clicked.front_took {
                    return Err(shared_app::took_focus(host));
                }
            }
            // Cut after its first press: final, never queued again.
            ClickEnd::Partial => {
                if let Some(window) = hit {
                    shared_app::note_click(id, window, point);
                }
                return Err(shared_app::partial_click(count));
            }
            // A queued element click whose window left the point while it
            // went out: nothing was sent.
            ClickEnd::Nothing if bound_to.is_some() => {
                return Err(ControlError::failed(
                    "the element's window is no longer at its center, as when it moved or another window covers it, so the queued click was not sent. Take a screenshot and get_window_state before you act again",
                ));
            }
            ClickEnd::Sent | ClickEnd::Nothing => {}
        }
    }
    if let Some(window) = hit {
        shared_app::note_click(id, window, point);
    }
    if stopped {
        return Err(stopped_input(id, "the click", hit.is_some()));
    }
    Ok(Arm::Finish(match hit {
        Some(window) => Ok(json!({ "windowId": window.window_id })),
        None => Err(ControlError::not_found(format!(
            "nothing at ({}, {}): no window there to click",
            p.number("x").unwrap_or(0.0) as i64,
            p.number("y").unwrap_or(0.0) as i64
        ))),
    }))
}

async fn drag_action(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Arm, ControlError> {
    let id = input_display(core, p, cx).await?;
    let from = global(core, id, p.require("fromX")?, p.require("fromY")?, cx)?;
    let to = global(core, id, p.require("toX")?, p.require("toY")?, cx)?;
    let modifiers = modifiers(p)?;
    let binding = display_binding(core, id, cx);
    if binding.kind == crate::model::DisplayKind::User {
        live_user_display_guard(core, &binding, cx)?;
        let button =
            Button::parse(p.string("button").as_deref().unwrap_or("left")).unwrap_or(Button::Left);
        let target_pid = hit_user_display_at(from, cx).await?;
        // Also reject dragging onto Agent Screen's own UI at enqueue time.
        let _ = hit_user_display_at(to, cx).await?;
        let area = cg::display_bounds(id);
        let (fx, fy) = real_click::display_point(from, area);
        let (tx, ty) = real_click::display_point(to, area);
        let button_tag = match button {
            Button::Left => "left",
            Button::Right => "right",
            Button::Middle => "middle",
        };
        return Ok(Arm::Early(
            queued_direct_input(
                core,
                connection,
                &binding,
                p,
                format!(
                    "direct-drag:{id}:{fx}:{fy}:{tx}:{ty}:{button_tag}:{}",
                    modifier_bits(modifiers)
                ),
                format!("Drag from ({fx}, {fy}) to ({tx}, {ty}) on the user's screen"),
                target_pid,
                crate::input_queue::DirectAction::Drag {
                    from,
                    to,
                    button: real_click_button(button),
                    flags: crate::mac::input::flags(modifiers).0,
                },
                cx,
            )
            .await,
        ));
    }
    outside_menu_bar(id, from)?;
    guard_agent_point(core, id, from, cx).await?;
    guard_agent_point(core, id, to, cx).await?;
    // The pop-up the agent's screenshot showed at the drag's start, if it
    // is aimed at one: no route presses anything else (#348).
    let aim = aimed_popup(p);
    let aimed = (aim, p);
    if p.flag("realInput") {
        return Ok(Arm::Early(
            queued_drag(
                core,
                connection,
                id,
                (from, Some(to)),
                modifiers,
                "Requested real-input retry",
                aimed,
                cx,
            )
            .await,
        ));
    }
    // A drag on a title bar moves the window, which posted events
    // can't do.
    if let Some(grab) = title_bar_for(id, from, aim, cx).await {
        aimed_at(id, p, aim, from, cx).await?;
        show_pointer(core, id, to, false, cx);
        if !drag_to(grab, to, cx).await {
            return Err(ControlError::failed(
                "the app would not let its window move",
            ));
        }
        return Ok(Arm::Early(reply(
            json!({ "movedWindow": true, "route": "placement" }),
        )));
    }
    // A drag from one window to another needs a system drag
    // session, which follows only the real pointer: posted, it
    // only selects what it grabbed (#166, ADR 0013, "Drags
    // between windows").
    let ends = off(cx, move || {
        let at = |p| crate::mac::input::window_at(p).map(|(w, _)| w);
        (at(from), at(to))
    })
    .await;
    if agent_screen_model::real_drag::between_windows(ends.0, ends.1) {
        return Ok(Arm::Early(
            queued_drag(
                core,
                connection,
                id,
                (from, Some(to)),
                modifiers,
                agent_screen_model::real_drag::BETWEEN_WINDOWS,
                aimed,
                cx,
            )
            .await,
        ));
    }
    // A web page takes a drag through the app's DevTools pipe, or
    // not at all (#37, ADR 0010).
    let refused = match web_route(from, cx).await {
        Route::Pipe(page) => {
            aimed_at(id, p, aim, from, cx).await?;
            return Ok(Arm::Early(
                pipe_drag(core, id, page, from, to, modifiers, cx).await,
            ));
        }
        Route::Refused(app) => Some(app),
        Route::Unmapped(why) => return Err(unmapped(why)),
        Route::Posted => None,
    };
    if let Some((target, _)) = off(cx, move || crate::mac::input::window_at(from)).await {
        // A slider's drag sets its value through accessibility.
        aimed_at(id, p, aim, from, cx).await?;
        let forwarder = core.update(cx, |c, _| c.forwarder(id));
        let guard = forwarder.clone();
        let changed = off(cx, move || {
            ax::drag_slider(target, from, to, || {
                !guard.agent_stopped() && windows::on_display(id).iter().any(|w| w.target == target)
            })
        })
        .await;
        if forwarder.agent_stopped() {
            return Err(ControlError::takeover(
                "input stopped during slider routing; inspect its current value before retrying",
            ));
        }
        let changed = changed.map_err(ControlError::failed)?;
        if changed {
            show_pointer(core, id, to, false, cx);
            return Ok(Arm::Early(reply(json!({ "route": "accessibility" }))));
        }
    }
    if let Some(app) = refused {
        return Ok(Arm::Early(
            queued_drag(
                core,
                connection,
                id,
                (from, Some(to)),
                modifiers,
                &devtools::refused_message(&app),
                aimed,
                cx,
            )
            .await,
        ));
    }
    shared_app::posted_press_allowed(from, "drag", cx).await?;
    let forwarder = show_pointer(core, id, from, true, cx);
    let Ok(dragged) = forwarder
        .drag(from, to, modifiers, aim.map(|aim| aim.window))
        .await
    else {
        forget_shown(id);
        return Err(popup_closed(id, p));
    };
    if dragged == Sent::Nowhere && forwarder.agent_stopped() {
        return Err(stopped_input(id, "the drag", false));
    }
    let released = match dragged {
        Sent::Stopped(at) => at,
        _ => to,
    };
    show_pointer(core, id, released, false, cx);
    if matches!(dragged, Sent::Stopped(_)) {
        return Err(ControlError::takeover(format!(
            "the user took over display {id} during the drag, which let go short of its target; near the start, the release may have acted on what it grabbed. Call wait_for_control to wait until they hand it back."
        )));
    }
    if dragged == Sent::Nowhere
        && let Some(busy) = app_busy(core, &forwarder, cx).await
    {
        return Err(busy);
    }
    if dragged == Sent::Nowhere {
        return Err(ControlError::not_found(format!(
            "nothing at ({}, {}) to drag",
            p.number("fromX").unwrap_or(0.0) as i64,
            p.number("fromY").unwrap_or(0.0) as i64
        )));
    }
    Ok(Arm::Finish(Ok(json!({ "route": "posted" }))))
}

async fn mouse_button_action(
    core: &Entity<Core>,
    connection: u64,
    down: bool,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Arm, ControlError> {
    let id = input_display(core, p, cx).await?;
    let generation = live_generation(core, id, cx);
    // The pop-up the agent's screenshot showed where the press goes, if it
    // is aimed at one: no route presses anything else (#348).
    let aim = aimed_popup(p).filter(|_| down);
    let aimed = (aim, p);
    // Without a point the button acts where the Agent Pointer is. A press
    // aimed at a pop-up goes where `handle` looked for it.
    let point = match (aim, p.number("x"), p.number("y")) {
        (Some(aim), ..) => aim.at,
        (None, Some(x), Some(y)) => global(core, id, x, y, cx)?,
        _ => pointer_point(core, id, cx)
            .ok_or_else(|| ControlError::invalid("no pointer position yet; give a coordinate"))?,
    };
    if down {
        outside_menu_bar(id, point)?;
        guard_agent_point(core, id, point, cx).await?;
        ensure_still_acting(core, id, generation, "before the press started", cx)?;
    }
    let grabbed = GRAB.with(|g| g.borrow_mut().remove(&id));
    if down && let Some(grab) = title_bar_for(id, point, aim, cx).await {
        aimed_at(id, p, aim, point, cx).await?;
        ensure_still_acting(core, id, generation, "while the press started", cx)?;
        show_pointer(core, id, point, true, cx);
        let window = grab.target.window_id;
        GRAB.with(|g| g.borrow_mut().insert(id, grab));
        return Ok(Arm::Early(reply(json!({ "windowId": window }))));
    }
    if !down && let Some(grab) = grabbed {
        show_pointer(core, id, point, false, cx);
        drag_to(grab, point, cx).await;
        return Ok(Arm::Early(reply(
            json!({ "windowId": grab.target.window_id }),
        )));
    }
    let modifiers = modifiers(p)?;
    if down {
        ensure_still_acting(core, id, generation, "before the press started", cx)?;
    }
    // A press in a web page goes through the app's DevTools pipe,
    // and so do the moves and the release after it (#37, ADR 0010).
    let held = HOLDS.with(|h| h.borrow_mut().remove(&id));
    if let Some(Hold::Pipe(drag)) = held {
        if down {
            off(cx, move || drag.cancel()).await;
        } else {
            show_pointer(core, id, point, false, cx);
            let window = drag.window();
            off(cx, move || drag.release(point)).await.map_err(|e| {
                ControlError::failed(format!("the release didn't reach the page: {e}"))
            })?;
            return Ok(Arm::Early(reply(json!({ "windowId": window }))));
        }
    }
    if down && p.flag("realInput") {
        return Ok(Arm::Early(
            queued_drag(
                core,
                connection,
                id,
                (point, None),
                modifiers,
                "Requested real-input press",
                aimed,
                cx,
            )
            .await,
        ));
    }
    if down {
        let route = web_route(point, cx).await;
        ensure_still_acting(core, id, generation, "before the press was sent", cx)?;
        match route {
            Route::Pipe(page) => {
                aimed_at(id, p, aim, point, cx).await?;
                // Keys go to the window pressed, as after a click.
                let window = page.window();
                show_pointer(core, id, point, true, cx).focus(window).await;
                ensure_still_acting(core, id, generation, "before the press was sent", cx)?;
                let window = window.window_id;
                let bits = modifier_bits(modifiers);
                let drag = off(cx, move || devtools::Drag::press(page, point, bits))
                    .await
                    .map_err(|e| {
                        ControlError::failed(format!("the press didn't reach the page: {e}"))
                    })?;
                if let Err(err) = ensure_still_acting(
                    core,
                    id,
                    generation,
                    "while the press started; the button was let go",
                    cx,
                ) {
                    off(cx, move || drag.cancel()).await;
                    return Err(err);
                }
                HOLDS.with(|h| h.borrow_mut().insert(id, Hold::Pipe(drag)));
                return Ok(Arm::Early(reply(json!({ "windowId": window }))));
            }
            Route::Unmapped(why) => return Err(unmapped(why)),
            Route::Refused(app) => {
                return Ok(Arm::Early(
                    queued_drag(
                        core,
                        connection,
                        id,
                        (point, None),
                        modifiers,
                        &devtools::refused_message(&app),
                        aimed,
                        cx,
                    )
                    .await,
                ));
            }
            Route::Posted => {}
        }
        shared_app::posted_press_allowed(point, "press", cx).await?;
        ensure_still_acting(core, id, generation, "before the press was sent", cx)?;
    }
    let forwarder = show_pointer(core, id, point, down, cx);
    let Ok(hit) = forwarder
        .button(point, down, modifiers, aim.map(|aim| aim.window))
        .await
    else {
        forget_shown(id);
        return Err(popup_closed(id, p));
    };
    if hit.is_none()
        && let Some(busy) = app_busy(core, &forwarder, cx).await
    {
        return Err(busy);
    }
    Ok(Arm::Finish(match hit {
        Some(window) => Ok(json!({ "windowId": window.window_id })),
        None if down && forwarder_stopped(core, id, cx) => Err(ControlError::takeover(format!(
            "the user took over display {id}, so the press was not sent. Call wait_for_control to wait until they hand it back."
        ))),
        None if down => Err(ControlError::not_found(
            "nothing under the pointer to press on",
        )),
        None => Err(ControlError::invalid("the left button is not down")),
    }))
}

async fn type_action(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Arm, ControlError> {
    let id = input_display(core, p, cx).await?;
    let text = p
        .string("text")
        .ok_or_else(|| ControlError::invalid("text is required"))?;
    let binding = display_binding(core, id, cx);
    if binding.kind == crate::model::DisplayKind::User {
        live_user_display_guard(core, &binding, cx)?;
        agent_screen_model::direct_input::reject_ime_flags(
            p.flag("viaInputMethod"),
            p.string("inputSource").as_deref(),
        )
        .map_err(ControlError::invalid)?;
        let target_pid = direct_keyboard_target_pid(cx).await?;
        let op = agent_screen_model::direct_input::type_operation_token(id, &text);
        let reason = agent_screen_model::direct_input::type_reason(&text);
        return Ok(Arm::Early(
            queued_direct_input(
                core,
                connection,
                &binding,
                p,
                op,
                reason,
                target_pid,
                crate::input_queue::DirectAction::Type { text },
                cx,
            )
            .await,
        ));
    }
    if p.flag("viaInputMethod") {
        let keys = crate::keychord::keys_for_text(&text).map_err(|c| {
            ControlError::invalid(format!(
                "{c:?} has no key on a US keyboard. Through the input method, type the keys it composes from, such as pinyin letters."
            ))
        })?;
        return Ok(Arm::Early(
            through_input_method(core, id, keys, p.string("inputSource"), cx).await,
        ));
    }
    let forwarder = core.update(cx, |c, _| c.forwarder(id));
    let bounds = cg::display_bounds(id);
    let chars: Vec<char> = crate::mac::input::typed_text(&text).chars().collect();
    let total = chars.len();
    let partial = |done: usize, e: ControlError| match done {
        0 => e,
        _ => ControlError::failed(format!(
            "typed {done} of {total} characters, then stopped: {} If you retry, type only the rest, or replace the whole field with set_value.",
            e.message
        )),
    };
    let _turn = keys_turn(core, id, &forwarder, bounds, cx).await?;
    let typed = async {
        let mut done = 0;
        // In runs of 20, about 100 ms each, so the user switching to
        // the app mid-way stops the rest; the app coming to the
        // front stops a run at the next key.
        while done < total {
            let gate = keys_gate(core, id, &forwarder, bounds, cx)
                .await
                .map_err(|e| partial(done, e))?;
            if let Gate::Beside(beside) = gate {
                let rest: String = chars[done..].iter().collect();
                return shared_app::type_text(id, beside, &rest, done, &forwarder, cx).await;
            }
            let run: String = chars[done..].iter().take(20).collect();
            let length = run.chars().count();
            match forwarder.type_text(run, bounds).await {
                Sent::Nowhere => {
                    if forwarder.agent_stopped() {
                        return Err(partial(done, stopped_input(id, "the text", false)));
                    }
                    return Err(partial(done, keys_refused(core, &forwarder, id, cx).await));
                }
                Sent::Dropped(shown) => {
                    let typed = done + length;
                    let shown: String = shown.chars().take(300).collect();
                    return Err(ControlError::failed(format!(
                        "sent {typed} of {total} characters, but the field holds {shown:?}, without some of them: the app dropped keys that came too fast, or changed the text. Typing stopped there. Select the field's text and type it again in shorter calls, a word or a few characters each, then check the field."
                    )));
                }
                Sent::Typed(typed) => {
                    let typed = done + typed;
                    return Err(ControlError::takeover(format!(
                        "the user took over display {id} after {typed} of {total} characters. Call wait_for_control, then take a screenshot before you type the rest."
                    )));
                }
                Sent::Fronted(typed) => done += typed,
                _ => done += length,
            }
        }
        // Return and Tab move on from what the last click picked.
        if chars.iter().any(|c| matches!(c, '\n' | '\r' | '\t')) {
            shared_app::forget(id);
        }
        Ok(json!({}))
    }
    .await;
    forwarder.keys_done().await;
    Ok(Arm::Finish(typed))
}

async fn key_action(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Arm, ControlError> {
    let id = input_display(core, p, cx).await?;
    let keys = p
        .string("keys")
        .ok_or_else(|| ControlError::invalid("keys is required"))?;
    let chords =
        KeyChord::parse_sequence(&keys).map_err(|e| ControlError::invalid(e.to_string()))?;
    let binding = display_binding(core, id, cx);
    if binding.kind == crate::model::DisplayKind::User {
        live_user_display_guard(core, &binding, cx)?;
        agent_screen_model::direct_input::reject_ime_flags(
            p.flag("viaInputMethod"),
            p.string("inputSource").as_deref(),
        )
        .map_err(ControlError::invalid)?;
        let repeat = p.int("repeat").unwrap_or(1).clamp(1, 50) as usize;
        let mut expanded = Vec::with_capacity(chords.len() * repeat);
        for chord in &chords {
            for _ in 0..repeat {
                expanded.push(*chord);
            }
        }
        let target_pid = direct_keyboard_target_pid(cx).await?;
        return Ok(Arm::Early(
            queued_direct_input(
                core,
                connection,
                &binding,
                p,
                format!("direct-key:{id}:{keys}:{repeat}"),
                format!("Press {keys} on the user's screen"),
                target_pid,
                crate::input_queue::DirectAction::Key {
                    chords: expanded,
                    label: keys,
                },
                cx,
            )
            .await,
        ));
    }
    if p.flag("viaInputMethod") {
        return Ok(Arm::Early(
            through_input_method(core, id, chords, p.string("inputSource"), cx).await,
        ));
    }
    let forwarder = core.update(cx, |c, _| c.forwarder(id));
    let repeat = p.int("repeat").unwrap_or(1);
    let bounds = cg::display_bounds(id);
    let total = chords.len();
    let names: Vec<&str> = keys.split_whitespace().collect();
    let partial = |pressed: usize, e: ControlError| match pressed {
        0 => e,
        _ => ControlError::failed(format!(
            "pressed {pressed} of {total} keys, then stopped: {} If you retry, press only the rest.",
            e.message
        )),
    };
    let _turn = keys_turn(core, id, &forwarder, bounds, cx).await?;
    let pressed = async {
        let mut notes = Vec::new();
        // Whether anything changed after the last key that pressed.
        let mut changed = None;
        for (pressed, chord) in chords.into_iter().enumerate() {
            if forwarder.agent_stopped() {
                return Err(ControlError::takeover(format!(
                    "the user took over display {id} after {pressed} of {total} keys. Call wait_for_control, then take a screenshot before you press the rest."
                )));
            }
            let gate = keys_gate(core, id, &forwarder, bounds, cx)
                .await
                .map_err(|e| partial(pressed, e))?;
            let name = names.get(pressed).copied().unwrap_or("key");
            if let Gate::Beside(beside) = gate {
                if repeat > 1 {
                    return Err(partial(
                        pressed,
                        shared_app::refusal(beside, &format!("{name} with repeat")),
                    ));
                }
                let (note, after) = shared_app::key(id, beside, chord, name, &forwarder, cx)
                    .await
                    .map_err(|e| partial(pressed, e))?;
                notes.push(note);
                changed = after.or(changed);
                continue;
            }
            // Select All needs a first responder, which an app in the
            // background lacks; set the selection through accessibility.
            if chord == KeyChord::parse("cmd+a").expect("a chord") {
                if forwarder.agent_stopped() {
                    return Err(partial(pressed, stopped_input(id, "the keys", false)));
                }
                if let Some(target) = forwarder.keys_target(bounds).await {
                    if forwarder.agent_stopped() {
                        return Err(partial(pressed, stopped_input(id, "the keys", false)));
                    }
                    let stop_check = forwarder.clone();
                    let selected = cx
                        .background_executor()
                        .spawn(async move {
                            ax::select_all(target, move || stop_check.agent_stopped())
                        })
                        .await;
                    if selected {
                        continue;
                    }
                }
                if forwarder.agent_stopped() {
                    return Err(partial(pressed, stopped_input(id, "the keys", false)));
                }
            }
            // A posted key may move focus on from what the last
            // click picked, as Tab does.
            shared_app::forget(id);
            let sent = forwarder.press(chord, repeat, bounds).await;
            if forwarder.agent_stopped() && sent.is_none_or(|n| n < repeat.max(1)) {
                let some = sent.is_some_and(|n| n > 0);
                return Err(partial(pressed, stopped_input(id, "the keys", some)));
            }
            match sent {
                None => {
                    return Err(partial(pressed, keys_refused(core, &forwarder, id, cx).await));
                }
                // The app came to the front partway through.
                Some(sent) if sent < repeat.max(1) => {
                    let why = match keys_gate(core, id, &forwarder, bounds, cx).await {
                        Ok(Gate::Beside(beside)) => {
                            shared_app::refusal(beside, "the rest").message
                        }
                        Err(e) => e.message,
                        Ok(Gate::Post) => "its app came to the front.".into(),
                    };
                    return Err(partial(
                        pressed,
                        ControlError::failed(format!(
                            "{name} went out {sent} of {repeat} times, then stopped: {why}"
                        )),
                    ));
                }
                Some(_) => {}
            }
        }
        Ok(match notes.is_empty() {
            true => json!({}),
            false => {
                let mut reply = json!({ "route": "accessibility", "note": notes.join(" ") });
                if let Some(changed) = changed {
                    reply["changed"] = json!(changed);
                }
                reply
            }
        })
    }
    .await;
    forwarder.keys_done().await;
    Ok(Arm::Finish(pressed))
}

async fn place_window_action(core: &Entity<Core>, p: &Args<'_>, cx: &mut AsyncApp) -> Reply {
    let id = input_display(core, p, cx).await?;
    let initial = core.read_with(cx, |c, _| c.displays.get(id).map(|d| (d.kind, d.lifetime)));
    let ensure_same_live = |cx: &AsyncApp| -> Result<(), ControlError> {
        core.read_with(cx, |c, _| {
            if initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt)) {
                Ok(())
            } else {
                Err(ended_during_lifetime_in(c, id, initial))
            }
        })
    };
    let wanted = p.int("windowId");
    let app = p.string("app").filter(|a| !a.is_empty());
    if wanted.is_none() && app.is_none() {
        return Err(ControlError::invalid("window_id or app is required"));
    }
    let asked = FrameRequest {
        x: p.number("x"),
        y: p.number("y"),
        width: p.number("width"),
        height: p.number("height"),
    };
    if asked.width.is_some_and(|w| w <= 0.0) || asked.height.is_some_and(|h| h <= 0.0) {
        return Err(ControlError::invalid("width and height must be above 0"));
    }
    // Why the display's own window didn't come back, should nothing else.
    let mut own_err: Option<ControlError> = None;
    // A window already on the display only takes its new frame.
    if let Some(wanted) = wanted {
        let here = off(cx, move || {
            windows::on_display(id)
                .into_iter()
                .find(|w| w.target.window_id as i64 == wanted)
        })
        .await;
        if let Some(window) = here {
            ensure_same_live(cx)?;
            return frame_window(core, id, initial, window.target, asked, cx).await;
        }
        // The display's own window, out of sight: minimized, its app hidden,
        // or on another Space. It comes back with its record, and nobody is
        // asked (#413).
        let own_away = off(cx, move || {
            let window = u32::try_from(wanted).ok()?;
            (windows::recorded_owner(window) == Some(id) && !cg::on_screen_ids().contains(&window))
                .then(|| windows::find_any(window))
                .flatten()
        })
        .await;
        if let Some(window) = own_away {
            ensure_same_live(cx)?;
            let target = window.target;
            let wid = target.window_id;
            // Still this display's, not taken back, and no Takeover: read
            // with the Take Back count, so a Take Back after this wins.
            let checked = core.update(cx, |c, _| {
                let flag = initial.and_then(|(_, lt)| c.live_flag(id, lt))?;
                let own = c.displays.get(id).is_some_and(|d| {
                    !d.takeover && d.records.contains_key(&wid) && !d.returned.contains(&wid)
                });
                // A Takeover the user starts meanwhile stops it at once.
                let forwarder = c.forwarder(id);
                Some((flag, own, windows::times_returned(wid), forwarder))
            });
            let Some((flag, own, seen, forwarder)) = checked else {
                return Err(ended_during_lifetime(core, id, initial, cx));
            };
            if !own {
                return Err(ControlError::failed(format!(
                    "window {wanted} ({}) is the user's now: they took it back",
                    window.app
                )));
            }
            log::info!(
                "display {id}: its window {wanted} ({}) is out of sight; bringing it back",
                window.app
            );
            let recovered = off(cx, move || {
                windows::recover_own_if(target, id, seen, || {
                    flag.load(std::sync::atomic::Ordering::Acquire)
                        && windows::recorded_owner(wid) == Some(id)
                        && !forwarder.agent_stopped()
                })
            })
            .await;
            match recovered {
                Ok(_) => {
                    ensure_same_live(cx)?;
                    return frame_window(core, id, initial, target, asked, cx).await;
                }
                // Taken back or Kept meanwhile: it stays with the user.
                Err(e) if windows::is_users(wid) => {
                    return Err(ControlError::failed(format!(
                        "window {wanted} ({}) stays with the user: {e}",
                        window.app
                    )));
                }
                // A closed window is in no Space: its app reopens it below.
                Err(e) => {
                    log::info!("display {id}: window {wanted} didn't come back ({e}); reopening");
                    own_err = Some(ControlError::failed(format!(
                        "could not bring window {wanted} ({}) back onto the display: {e}",
                        window.app
                    )));
                }
            }
        }
    }
    // The app the agent named, resolved once: by a running app's
    // name or bundle id, an installed app's name, or an .app path.
    let named: Option<(NamedApp, Option<access::AppId>)> = match app.clone() {
        Some(text) => Some(
            off(cx, move || {
                let found = app::identify(&text);
                let named = NamedApp::new(&text, found.as_ref().map(|f| f.bundle_id.clone()));
                (named, found)
            })
            .await,
        ),
        None => None,
    };
    let matcher = named.as_ref().map(|(n, _)| n.clone());
    // A window on another of the session's displays moves over as a
    // Placement, with no Window Request (ADR 0016).
    let others: Vec<DisplayId> = core.read_with(cx, |c, _| {
        c.displays
            .get(id)
            .and_then(|d| d.session())
            .map(|key| c.displays.of_session(key))
            .unwrap_or_default()
            .into_iter()
            .filter(|&o| o != id)
            .collect()
    });
    if !others.is_empty() {
        let found = off(cx, {
            let matcher = matcher.clone();
            move || {
                let mut ids = AppIds::default();
                // The app has a window here already: that one is
                // what the agent means, as before ADR 0016.
                if wanted.is_none()
                    && windows::on_display(id)
                        .iter()
                        .any(|w| w.layer == 0 && is_named(w, None, matcher.as_ref(), &mut ids))
                {
                    return Vec::new();
                }
                let mut found = Vec::new();
                for o in others {
                    for w in windows::on_display(o) {
                        if (wanted.is_some() || w.layer == 0)
                            && is_named(&w, wanted, matcher.as_ref(), &mut ids)
                        {
                            found.push((o, w.target));
                        }
                    }
                }
                found
            }
        })
        .await;
        // A window_id names one window: move_between_own says why
        // it can't move. By app name, a window the user took back
        // or made, or one on a display they operate, is skipped for
        // the next (ADR 0016).
        let pick = match (wanted, found.first()) {
            (Some(_), first) => first.copied(),
            (None, _) => core.update(cx, |c, _| {
                for &(from, _) in &found {
                    sync_user_made(c, from);
                }
                c.displays.first_movable(id, &found)
            }),
        };
        if let Some((from, target)) = pick {
            ensure_same_live(cx)?;
            return move_between_own(core, from, id, initial, target, asked, cx).await;
        }
    }
    let words = p
        .string("userInstruction")
        .map(|w| access::user_instruction(&w))
        .transpose()
        .map_err(ControlError::invalid)?;
    let timeout = p.number("timeoutSeconds");
    let intent = window_turn::Intent {
        purpose: super::turn::purpose_arg(p.0)?,
        expect_secs: super::turn::expect_seconds_arg(p.0)?,
    };
    // A window of an app the agent started is its own to place.
    let mut ids = AppIds::default();
    let stray = strays(core, id, cx)
        .await
        .into_iter()
        .find(|w| is_named(w, wanted, matcher.as_ref(), &mut ids));
    let Some(window) = stray else {
        // Any other window is the user's until they hand it over.
        // The user's windows that match, front to back, with their
        // apps' bundle ids, which Window Access goes by.
        // A window stuck on a spare is the user's, and so is one waiting on
        // the Transit Display (ADR 0031) and one on an Agent Display no
        // session holds, such as one the user made with Peek's + (ADR 0017).
        let (spares, unheld) = core.read_with(cx, |c, _| {
            let mut ids = c.spare_ids();
            ids.extend(c.displays.transit.display);
            let unheld = c.displays.unheld_ids();
            ids.extend(unheld.iter().copied());
            (ids, unheld)
        });
        let mut candidates: Vec<(windows::Window, Option<String>)> = off(cx, {
            let matcher = matcher.clone();
            move || {
                let mut ids = AppIds::default();
                let mut candidates = Vec::new();
                for w in windows::all() {
                    if w.layer == 0
                        && (windows::display_role(&w).accepts_window_request()
                            || windows::on_any(&w.bounds, &spares))
                        && is_named(&w, wanted, matcher.as_ref(), &mut ids)
                    {
                        let bundle = ids.of(w.target.pid).1.clone();
                        candidates.push((w, bundle));
                    }
                }
                candidates
            }
        })
        .await;
        for (w, _) in &candidates {
            if windows::on_any(&w.bounds, &unheld) {
                log::info!(
                    "display {id}: place_window found window {} ({}) on a display no session holds; it goes as the user's window, by the Autonomy Mode or the card",
                    w.target.window_id,
                    w.app
                );
            }
        }
        let mut recovering = false;
        if candidates.is_empty() {
            // Another session's window, or one on a Review Display:
            // only the user gives it (ADR 0017).
            if let Some((theirs, held)) = held_window(core, id, wanted, matcher.clone(), cx).await {
                ensure_same_live(cx)?;
                return take_held(
                    core, id, initial, theirs, held, words, timeout, intent, asked, cx,
                )
                .await;
            }
            // One the user minimized, whose app they hid, or on another
            // Space: it comes onto the display with no Window Request, since
            // the user can't see it where it is (#221, #413).
            let away = off(cx, {
                let matcher = matcher.clone();
                move || put_away_candidates(wanted, matcher.as_ref())
            })
            .await;
            candidates = match away {
                Ok(away) => {
                    recovering = !away.is_empty();
                    away
                }
                Err(refusal) => {
                    let name = app.clone().unwrap_or_else(|| "the".into());
                    return Err(ControlError::not_found(format!(
                        "could not bring the {name} window onto the display: {}",
                        refusal.reason()
                    )));
                }
            };
        }
        let mut recover_err = own_err.take();
        if recovering && words.is_none() {
            ensure_same_live(cx)?;
            match recover_onto(core, id, initial, &candidates, cx).await? {
                Recovery::Placed(mut reply, target) => {
                    ensure_same_live(cx)?;
                    reply.extend(frame_window(core, id, initial, target, asked, cx).await?);
                    return Ok(reply);
                }
                // The rest go through the consent flow below.
                Recovery::NeedsConsent(keep, err) => {
                    recover_err = err;
                    candidates = keep.into_iter().map(|i| candidates[i].clone()).collect();
                }
                Recovery::Failed(err) => {
                    recover_err = err;
                    candidates.clear();
                }
            }
        }
        if candidates.is_empty() {
            // A running app with no window on screen: its window is closed,
            // or its put-away ones didn't come. It reopens onto the display,
            // as a click on its Dock icon would show it (#413).
            let reopen = off(cx, {
                let named = named.clone();
                move || closed_app(wanted, named.as_ref())
            })
            .await;
            if let Some((pid, bundle, name)) = reopen {
                ensure_same_live(cx)?;
                return reopen_for_place(
                    core,
                    id,
                    initial,
                    pid,
                    bundle,
                    name,
                    wanted,
                    asked,
                    recover_err,
                    cx,
                )
                .await;
            }
            if let Some(err) = recover_err {
                return Err(err);
            }
            let text = app.clone().unwrap_or_default();
            let holders = core.read_with(cx, |c, _| Holders::of(c, id));
            let (message, lock_why) = off(cx, move || {
                let message = match (wanted, named) {
                    (Some(window), _) => no_such_window(window, &holders),
                    (None, Some((named, found))) => {
                        no_app_window(id, &text, &named, found, &holders)
                    }
                    (None, None) => unreachable!("window_id or app is required"),
                };
                (message, ax::lock_shield_error_message())
            })
            .await;
            log::info!("display {id}: place_window offered nothing: {message}");
            if let Some(why) = lock_why {
                return Err(ControlError::failed(format!("{message}: {why}")));
            }
            return Err(ControlError::not_found(message));
        }
        ensure_same_live(cx)?;
        // The user's word names its window: the front one. A grant
        // takes the first window it covers, past one the user just
        // took back; with none, the Autonomy Mode decides, and else the
        // user is asked for the front one.
        let granted = if words.is_some() {
            None
        } else {
            let keys: Vec<(WindowTarget, Option<String>)> = candidates
                .iter()
                .map(|(w, b)| (w.target, b.clone()))
                .collect();
            core.read_with(cx, |c, _| c.displays.grantable(id, &keys))
        };
        let mut pick = granted.unwrap_or(0);
        let mut note = None;
        let mut held_after_wait = None;
        let mut wait_seq = None;
        let mode = crate::autonomy::mode();
        if words.is_none() && granted.is_none() && mode.acts() {
            match by_mode(core, id, initial, &candidates, timeout, intent.clone(), cx).await? {
                ByMode::Took(mut reply, target) => {
                    ensure_same_live(cx)?;
                    reply.extend(frame_window(core, id, initial, target, asked, cx).await?);
                    return Ok(reply);
                }
                ByMode::Ask {
                    index,
                    why,
                    held,
                    seq,
                } => {
                    pick = index;
                    note = why;
                    held_after_wait = held;
                    wait_seq = seq;
                }
            }
        }
        ensure_same_live(cx)?;
        let (theirs, bundle_id) = candidates.into_iter().nth(pick).expect("a candidate");
        let target = theirs.target;
        if let Some(other) = held_after_wait {
            let mut reply = request_window(
                core,
                id,
                initial,
                theirs,
                Some(other),
                note,
                wait_seq,
                timeout,
                intent.clone(),
                cx,
            )
            .await?;
            ensure_same_live(cx)?;
            reply.extend(frame_window(core, id, initial, target, asked, cx).await?);
            return Ok(reply);
        }
        let authority = match &words {
            Some(_) => Authority::Once,
            None => Authority::Grant { bundle_id },
        };
        let allowed = core.read_with(cx, |c, _| c.displays.may_hand_over(id, target, &authority));
        let mut reply = match allowed {
            Ok(()) => hand_over(core, id, initial, theirs, authority, words, None, cx).await?,
            // Not covered by the grant: the user answers on a card.
            Err(Refusal::NotGranted | Refusal::Excluded) if words.is_none() => {
                request_window(
                    core,
                    id,
                    initial,
                    theirs,
                    None,
                    note,
                    wait_seq,
                    timeout,
                    intent.clone(),
                    cx,
                )
                .await?
            }
            // A stray another session's display records, on the
            // user's screen: the user decides (ADR 0017).
            Err(Refusal::Elsewhere) => {
                let held = core.read_with(cx, |c, _| {
                    c.displays.held_by_at(id, target, None, c.elapsed_ms())
                });
                return match held {
                    Some(held) => {
                        take_held(
                            core, id, initial, theirs, held, words, timeout, intent, asked, cx,
                        )
                        .await
                    }
                    None => Err(ControlError::failed(
                        Refusal::Elsewhere.message(&theirs.app),
                    )),
                };
            }
            Err(Refusal::Takeover) => {
                return Err(ControlError::takeover(
                    Refusal::Takeover.message(&theirs.app),
                ));
            }
            Err(refusal) => {
                return Err(ControlError::failed(refusal.message(&theirs.app)));
            }
        };
        ensure_same_live(cx)?;
        reply.extend(frame_window(core, id, initial, target, asked, cx).await?);
        return Ok(reply);
    };
    ensure_same_live(cx)?;
    // A window this display recorded before keeps that record if
    // it can't be placed: it stays a stray either way.
    let before = core.read_with(cx, |c, _| {
        c.displays
            .get(id)
            .and_then(|d| d.records.get(&window.target.window_id).cloned())
    });
    // A stray the session's other display recorded goes over with
    // that record, so a Handover stays one (ADR 0016).
    let recorded_by = core.read_with(cx, |c, _| {
        c.displays
            .list
            .iter()
            .find(|d| {
                d.id != id
                    && c.displays.same_session(id, d.id)
                    && d.records.contains_key(&window.target.window_id)
            })
            .map(|d| d.id)
    });
    let (moved, claim_serial) = match recorded_by {
        Some(from) => (
            Some(core.update(cx, |c, cx| {
                if !initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt)) {
                    return Err(ended_during_lifetime_in(c, id, initial));
                }
                cx.notify();
                c.displays
                    .move_between(from, id, window.target, false)
                    .map_err(ControlError::failed)
            })?),
            None,
        ),
        None => {
            let serial = core.update(cx, |c, cx| {
                if !initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt)) {
                    return Err(ended_during_lifetime_in(c, id, initial));
                }
                let serial = c.displays.claim_on(id, window.target, Origin::Placed, None);
                cx.notify();
                Ok(serial)
            })?;
            (None, serial)
        }
    };
    let expected_serial = moved.as_ref().map(|m| m.to_serial).or(claim_serial);
    let place_reopen = match moved.as_ref() {
        Some(m) => reopened_token(window.target)
            .map(|token| ReopenCheck::TokenFrom {
                token,
                from: m.from,
                allow_from_source: true,
            })
            .unwrap_or(ReopenCheck::None),
        None => ReopenCheck::IfReopened.resolve_initial(window.target),
    };
    if let Err(e) = place_and_hold_for_lifetime_with(
        core,
        window.target,
        id,
        initial,
        None,
        None,
        None,
        expected_serial,
        None,
        place_reopen,
        cx,
    )
    .await
    {
        let same_lt_now = core.read_with(cx, |c, _| same_lifetime_in(c, id, initial));
        let physically_on_id = same_lt_now
            && off(cx, move || {
                windows::physically_on_display(id, window.target)
            })
            .await;
        // Still a stray, so the agent can try again — unless the window is
        // physically sitting on `id` (e.g. AXPosition landed before AXSize
        // cancelled and returning it failed) or a newer Hand Over replaced the
        // record (#413).
        let ended_err = core.update(cx, |c, cx| {
            let same_lt = same_lifetime_in(c, id, initial);
            let same_live = initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt));
            if same_lt && !physically_on_id {
                match moved {
                    Some(moved) => c.displays.undo_move(moved),
                    None => c.displays.restore_record_on_if(
                        id,
                        window.target.window_id,
                        claim_serial,
                        before,
                    ),
                }
                cx.notify();
            }
            (!same_live).then(|| ended_during_lifetime_in(c, id, initial))
        });
        if let Some(err) = ended_err {
            return Err(err);
        }
        return Err(ControlError::failed(format!(
            "could not move the window: {e}"
        )));
    }
    ensure_same_live(cx)?;
    frame_window(core, id, initial, window.target, asked, cx).await
}

async fn window_state_action(
    core: &Entity<Core>,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let scope = read_scope(p)?;
    let want_image = p.0.get("image") != Some(&Value::Bool(false));
    let id = display(core, p, false, cx)?;
    let binding = display_binding(core, id, cx);
    let window = window_on(core, id, p, cx).await?;
    let target = window.target;
    if binding.kind == crate::model::DisplayKind::User {
        verify_user_display_window_read(core, &binding, target, cx).await?;
    }
    let root = read_root(core, id, target, scope.root, cx).await?;
    if binding.kind == crate::model::DisplayKind::User {
        verify_user_display_window_read(core, &binding, target, cx).await?;
    }
    let area = cg::display_bounds(id);
    let origin = (area.x, area.y);
    let scale = display_scale(core, id, cx);
    let size = (window.bounds.width, window.bounds.height);
    // Walk the accessibility tree and capture the window picture in
    // parallel: both are read-only and run on background threads.
    let started = Instant::now();
    let walk_task = cx.background_executor().spawn(async move {
        let res = ax::snapshot(target, origin, scale, root.map(|r| r.0), scope.max_depth);
        (res, started.elapsed())
    });
    let shot_task = want_image.then(|| {
        cx.background_executor().spawn(async move {
            let shot = screenshot::window(target, size)?;
            Ok::<_, String>(encode_shot(shot))
        })
    });
    let ((snapshot, walked), shot) = match shot_task {
        Some(shot_task) => {
            let (walk, shot) = futures::future::join(walk_task, shot_task).await;
            (walk, Some(shot))
        }
        None => (walk_task.await, None),
    };
    // The window is there, so this isn't `not_found`, which
    // reads as closed: the app is busy, or AX is off.
    let snapshot = snapshot.map_err(|error| match error {
        ax::SnapshotError::WindowUnavailable => ControlError::failed(
            "the app didn't answer accessibility in time, or Accessibility isn't granted; call get_window_state again",
        ),
        ax::SnapshotError::RootUnavailable => ControlError::invalid(
            "the root element no longer belongs to this window; call get_window_state without root to find it again",
        ),
    })?;
    let count = snapshot.elements.len();
    let complete = scope.root.is_none() && !snapshot.truncated && !snapshot.depth_limited;
    if binding.kind == crate::model::DisplayKind::User {
        verify_user_display_window_read(core, &binding, target, cx).await?;
    }
    let tree = core.update(cx, |c, _| {
        let numbers = c.elements.entry((id, window.target.window_id)).or_default();
        numbers::relabel(
            &snapshot.tree,
            &numbers.refresh(snapshot.elements, complete),
        )
    });
    let mut result = match shot {
        Some(shot) => shot.map_err(ControlError::failed)?.into_json(),
        None => json!({}),
    };
    log::debug!(
        "windowState {}: {count} elements in {} ms, picture by {} ms",
        target.window_id,
        walked.as_millis(),
        started.elapsed().as_millis()
    );
    result["window"] = in_shot(window.json(), scale);
    result["tree"] = json!(tree);
    result["elements"] = json!(count);
    result["truncated"] = json!(snapshot.truncated);
    result["depthLimited"] = json!(snapshot.depth_limited);
    result["root"] = json!(scope.root);
    // The window's app and its App Note (ADR 0037): the MCP server shows
    // the note once per session.
    let bundle = off(cx, move || app::bundle_id(target.pid)).await;
    if let Some(bundle) = &bundle {
        result["window"]["bundleId"] = json!(bundle);
    }
    if let Some(note) = crate::app_notes::reply_value(bundle.as_deref()) {
        result["appNote"] = note;
    }
    add_strayed(core, id, &mut result, cx);
    Ok(result)
}

/// The placed window's app and its App Note (ADR 0037), on a
/// `placeWindow` reply that names the window.
async fn add_app_note_placed(reply: &mut Map<String, Value>, cx: &mut AsyncApp) {
    let Some(window) = reply
        .get("windowId")
        .or_else(|| reply.get("window")?.get("windowId"))
        .and_then(Value::as_u64)
        .and_then(|w| u32::try_from(w).ok())
    else {
        return;
    };
    let bundle = off(cx, move || {
        windows::find_any(window).and_then(|w| app::bundle_id(w.target.pid))
    })
    .await;
    let Some(bundle) = bundle else {
        return;
    };
    if let Some(note) = crate::app_notes::reply_value(Some(&bundle)) {
        reply.insert("appNote".into(), note);
    }
    reply.insert("bundleId".into(), json!(bundle));
}

async fn element_action(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Arm, ControlError> {
    let scope = read_scope(p)?;
    let id = input_display(core, p, cx).await?;
    // Bind display kind, lifetime, session ownership, and Forwarder BEFORE any
    // await so detaching or tearing down the display mid-call stops this
    // handle instead of letting a later lookup fabricate a fresh unstopped one.
    let binding = display_binding(core, id, cx);
    let forwarder = core.update(cx, |c, _| c.forwarder(id));
    let window = window_on(core, id, p, cx).await?;
    // A User Display checks macOS prompts before each action fires instead
    // (ADR 0032); the prompt is already on the user's screen.
    if binding.kind != crate::model::DisplayKind::User {
        guard_prompt_window(id, window.target, cx).await?;
    } else {
        // Protected App policy first: nothing reads the window's tree
        // before it allows that.
        verify_user_display_window_read(core, &binding, window.target, cx).await?;
    }
    // Validate the requested result root before any action occurs.
    read_root(core, id, window.target, scope.root, cx).await?;
    let index = p
        .int("element")
        .ok_or_else(|| ControlError::invalid("element is required"))?;
    let element = core.read_with(cx, |c, _| {
        let numbers = c.elements.get(&(id, window.target.window_id));
        numbers.map(|n| (n.get(index as usize).cloned(), n.issued(index as usize)))
    });
    let element = match element {
        None => {
            return Err(ControlError::invalid(
                "call get_window_state for this window first",
            ));
        }
        Some((None, true)) => {
            return Err(ControlError::not_found(format!(
                "element {index} is no longer in the window; call get_window_state again"
            )));
        }
        Some((None, false)) => {
            return Err(ControlError::not_found(format!(
                "no element {index}; call get_window_state again"
            )));
        }
        Some((Some(element), _)) => element,
    };
    let current = ax::Sendable(element.clone());
    let target = window.target;
    match off(cx, move || ax::belongs(current.get(), target, true)).await {
        Some(true) => {}
        Some(false) => {
            return Err(ControlError::not_found(format!(
                "element {index} is no longer in this window; call get_window_state again"
            )));
        }
        None => {
            return Err(ControlError::failed(
                "the app didn't answer accessibility in time; it may be busy. Nothing was done; try again shortly",
            ));
        }
    }
    let action = p.string("action").unwrap_or_else(|| "press".into());
    if binding.kind == crate::model::DisplayKind::User {
        live_user_display_guard(core, &binding, cx)?;
        return Ok(Arm::Early(
            user_element_action(
                core,
                connection,
                &binding,
                p,
                window.target,
                index as u64,
                &action,
                &element,
                p.string("value"),
                cx,
            )
            .await,
        ));
    }
    // A menu bar title lists its items rather than opening a menu
    // on the user's own menu bar.
    if matches!(action.as_str(), "press" | "click" | "show_menu") {
        let item = ax::Sendable(element.clone());
        let menu = cx
            .background_executor()
            .spawn(async move { ax::menu_items(item.get(), 0) })
            .await;
        if let Some(menu) = menu {
            let tree = core.update(cx, |c, _| {
                let numbers = c.elements.entry((id, window.target.window_id)).or_default();
                numbers::relabel(&menu.tree, &numbers.extend(menu.elements))
            });
            return Ok(Arm::Early(reply(json!({ "menu": tree }))));
        }
    }
    // Beside the user's window of the same app, a menu would open
    // in their front app and take their keyboard (#110).
    let item = ax::Sendable(element.clone());
    if let Some(refusal) = shared_app::element_refusal(window.target, &action, &item, cx).await {
        return Err(refusal);
    }
    if action == "read_text" {
        let item = ax::Sendable(element.clone());
        let (value, selected) = cx
            .background_executor()
            .spawn(async move {
                let e = item.get();
                (
                    ax::string_attribute(e, "AXValue"),
                    ax::string_attribute(e, "AXSelectedText"),
                )
            })
            .await;
        if value.is_none() && selected.is_none() {
            return Err(ControlError::not_found("the element has no text to read"));
        }
        return Ok(Arm::Early(reply(
            json!({ "text": value, "selected": selected.filter(|s| !s.is_empty()) }),
        )));
    }
    // Electron takes a menu item pressed through accessibility for
    // its shortcut: AppKit runs the press with no current event, and
    // Electron reads only a mouse event as a click (#39). An item of
    // its menu bar goes through the Input Queue as a real click
    // while a text field has focus, where apps ignore shortcuts, or
    // when the agent asks with real_input.
    let real_input = match p.0.get("realInput") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(value)) => Some(*value),
        Some(_) => return Err(ControlError::invalid("realInput must be true or false")),
    };
    if real_input.is_some() && action != "press" {
        return Err(ControlError::invalid(
            "real_input applies to press on a menu item of an Electron app's menu bar",
        ));
    }
    // A press on a menu item takes the app's turn (ADR 0030).
    let mut menu_item = false;
    let menu_note = if action == "press" {
        let (item, target) = (ax::Sendable(element.clone()), window.target);
        let pid = target.pid;
        let (press, path) = off(cx, move || {
            let e = item.get();
            if ax::string_attribute(e, "AXRole").as_deref() != Some("AXMenuItem") {
                return (None, None);
            }
            let electron = app::is_electron(pid);
            let path = electron
                .then(|| ax::menu_bar_path(e))
                .flatten()
                .filter(|(owner, _)| *owner == pid)
                .map(|(_, path)| path);
            let enabled = ax::attribute(e, "AXEnabled")
                .and_then(|v| {
                    v.downcast_ref::<objc2_core_foundation::CFBoolean>()
                        .map(|b| b.as_bool())
                })
                .unwrap_or(true);
            let press = agent_screen_model::menu_press::Press {
                in_menu_bar: path.is_some() && enabled,
                apple_menu: path
                    .as_ref()
                    .and_then(|p| p.first())
                    .is_some_and(|(index, _)| *index == 0),
                electron,
                editing: electron && ax::editing(target),
                real_input,
            };
            (Some((press, app::is_vs_code_based(pid))), path)
        })
        .await;
        menu_item = press.is_some();
        if let (Some((press, _)), Some(path)) = (press, &path)
            && press.route() == agent_screen_model::menu_press::Route::RealClick
        {
            let path = path.clone();
            return Ok(Arm::Early(
                queued_menu_press(core, connection, id, p, window.target, path, cx).await,
            ));
        }
        // While a real click on the item waits or runs, a press
        // through accessibility would choose it a second time.
        if let Some(path) = &path {
            let operation = menu_operation(window.target, path);
            let outstanding = core.read_with(cx, |c, _| {
                c.input_queue.owner(id, connection).is_ok_and(|owner| {
                    c.input_queue.queue.requests().any(|r| {
                        r.owner == owner && r.operation == operation && !r.status.terminal()
                    })
                })
            });
            if outstanding {
                return Err(ControlError::invalid(
                    "a real click on this menu item still waits for the user's approval or runs; use input_queue to withdraw it before pressing the item through accessibility",
                ));
            }
        }
        if real_input == Some(true) {
            return Err(ControlError::invalid(
                "real_input applies to press on an enabled menu item of an Electron app's own menu bar, not the Apple menu",
            ));
        }
        press
            .filter(|(press, _)| press.electron)
            .map(|(_, vs_code)| {
                if vs_code {
                    VS_CODE_MENU_NOTE
                } else {
                    ELECTRON_MENU_NOTE
                }
            })
    } else {
        None
    };
    // A menu bar command acts on the app's key window, the user's
    // while they work in another window of it (#110).
    if let Some(refusal) = shared_app::menu_bar_refusal(window.target, &action, &item, cx).await {
        return Err(refusal);
    }
    // Held through the press and the focus after it: another session's
    // keys or click can't move the app's key window in between.
    let menu_turn = match menu_item {
        true => Some(app_turn(core, id, window.target.pid, What::Menu, cx).await?),
        false => None,
    };
    if matches!(action.as_str(), "focus" | "set_value" | "press") {
        if forwarder.agent_stopped() {
            return Err(ControlError::takeover(format!(
                "the user took over display {id} during {action}, and nothing was sent. Call wait_for_control to wait until they hand it back."
            )));
        }
        forwarder.remember_user_window(window.target.pid).await;
    }
    let action_note = match act(
        core,
        id,
        window.target,
        &action,
        &element,
        p.string("value"),
        forwarder.clone(),
        cx,
    )
    .await
    {
        // Only the user's front app refused it, before anything was sent:
        // it waits in the Input Queue as a click at the element's center
        // (#219). Element numbers go stale, so the click holds a point.
        Err(e) if e.code == "front_blocked" => {
            drop(menu_turn);
            let params =
                match element_click(core, id, window.target, &action, &element, p, cx).await {
                    Ok(params) => params,
                    Err(None) => return Err(ControlError::failed(e.message)),
                    Err(Some(why)) => {
                        return Err(ControlError::failed(format!(
                            "{}. It can't wait for the user to leave the app either: {why}.",
                            e.message.trim_end_matches('.')
                        )));
                    }
                };
            return Ok(Arm::Early(
                super::front_queue::queue_if_blocked(
                    core,
                    connection,
                    "click",
                    &Args(&params),
                    Err(e),
                    Some(element_operation(p)),
                    cx,
                )
                .await,
            ));
        }
        other => other?,
    };
    // Typing after focusing a field, or pressing in a window, goes
    // to that window, as it would after a click there.
    if matches!(action.as_str(), "focus" | "set_value" | "press") && !forwarder.agent_stopped() {
        forwarder.focus(window.target).await;
    }
    drop(menu_turn);
    if forwarder.agent_stopped() {
        return Err(ControlError::takeover(format!(
            "the user took over display {id} during {action}, and nothing more was sent; the action may already have taken effect. Call wait_for_control to wait until they hand it back."
        )));
    }
    if let Some(note) = menu_note.map(String::from).or(action_note) {
        return Ok(Arm::Early(reply(json!({ "note": note }))));
    }
    Ok(Arm::Finish(Ok(json!({}))))
}

/// The windows a queued element action's click may go to (`element_click`):
/// None for an agent's own click, which goes wherever its point is.
pub(super) fn own_windows(p: &Args<'_>) -> Option<Vec<u32>> {
    let own = p.0.get("ownWindows")?.as_array()?;
    Some(
        own.iter()
            .filter_map(|w| w.as_u64().map(|w| w as u32))
            .collect(),
    )
}

/// What names an element action in the Input Queue, so the same call
/// again finds the click it waits as (`front_queue::rejoin`).
fn element_operation(p: &Args<'_>) -> String {
    let field = |key: &str| p.0.get(key).cloned().unwrap_or(Value::Null);
    let call = json!({
        "displayId": field("displayId"),
        "windowId": field("windowId"),
        "element": field("element"),
        "action": field("action"),
        "value": field("value"),
        "realInput": field("realInput"),
    });
    format!("elementAction {call}")
}

/// What is at an element's center: the window there, by the window its
/// panels belong to, must be the requested one or the element's own, as a
/// sheet of it, for a click to stand for its press. With the element's own
/// windows, which the click checks again as it goes out.
async fn element_center(
    element: &ax::Element,
    window: WindowTarget,
    center: Option<(f64, f64)>,
    cx: &mut AsyncApp,
) -> (Center, Vec<u32>) {
    let e = ax::Sendable(element.clone());
    let (at_center, enclosing) = off(cx, move || {
        (
            center.and_then(|c| crate::mac::input::host_at(c).map(|(w, _)| w.window_id)),
            ax::enclosing_window_id(e.get()),
        )
    })
    .await;
    let own: Vec<u32> = [Some(window.window_id), enclosing]
        .into_iter()
        .flatten()
        .collect();
    (Center::of(center.is_some(), at_center, &own), own)
}

/// Why a click at an element's center can't reach it.
fn unreachable_center(at: Center) -> &'static str {
    match at {
        Center::OffDisplay => {
            "its center is not on the display. Call scroll_into_view on it, then get_window_state, and try again"
        }
        Center::NoWindow => {
            "no window that takes a click is at its center. Take a screenshot and get_window_state before you retry"
        }
        Center::Covered | Center::Window => {
            "another window covers its center, and the click would land there. Move that window or close it, then try again"
        }
    }
}

/// The `click` call an element action stands for, to wait in the Input
/// Queue: at the element's center, in screenshot pixels, with its button
/// and count. The queue keeps the window at that point and runs the click
/// only while it is still there, so that window must be the element's
/// own (`Center`). Err(None) for an action that is no click, Err(Some)
/// with why the click can't reach the element.
async fn element_click(
    core: &Entity<Core>,
    id: DisplayId,
    window: WindowTarget,
    action: &str,
    element: &ax::Element,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Params, Option<String>> {
    let (button, count) = match action {
        "press" | "click" => ("left", 1),
        "double_click" => ("left", 2),
        "right_click" => ("right", 1),
        _ => return Err(None),
    };
    let e = ax::Sendable(element.clone());
    let bounds = cg::display_bounds(id);
    let center = off(cx, move || ax::frame(e.get()))
        .await
        .map(|f| f.mid())
        .filter(|c| bounds.contains(*c));
    let (at, own) = element_center(element, window, center, cx).await;
    let (Center::Window, Some((x, y))) = (at, center) else {
        return Err(Some(unreachable_center(at).to_string()));
    };
    let scale = display_scale(core, id, cx);
    let mut params = Params::new();
    params.insert("displayId".into(), json!(id));
    // Unrounded, so the point maps back to the element's center itself.
    params.insert("x".into(), json!((x - bounds.x) * scale));
    params.insert("y".into(), json!((y - bounds.y) * scale));
    params.insert("button".into(), json!(button));
    params.insert("count".into(), json!(count));
    // The queue keeps the window at the point only if it is one of these,
    // and the click goes out only to one of them (`own_windows`).
    params.insert("ownWindows".into(), json!(own));
    if let Some(key) = p.0.get("sessionKey") {
        params.insert("sessionKey".into(), key.clone());
    }
    if let Some(purpose) = p.0.get("purpose") {
        params.insert("purpose".into(), purpose.clone());
    }
    if let Some(expect_secs) = p.0.get("expectSeconds") {
        params.insert("expectSeconds".into(), expect_secs.clone());
    }
    Ok(params)
}

/// Methods that see or drive the display. The rest (ending a display,
/// asking for help, waiting for control) work without permissions.
fn needs_permissions(method: &str) -> bool {
    !matches!(
        method,
        "endDisplay"
            | "requestHelp"
            | "requestControl"
            | "withdrawControlRequest"
            | "waitForControl"
            | "setDisposition"
            | "windowAccess"
            | "listWindows"
            | "agentReady"
            | "reportContext"
            | "fileReport"
            | "inputQueue"
            | "cancelWaitForChange"
            // The way out of a permission macOS won't turn on.
            | "resetPermissions"
    ) && !method.starts_with("debug")
}

/// Fail with what the user has to do when a permission is missing, and put
/// the setup window in front of them once for each state.
async fn permitted(cx: &mut AsyncApp) -> Result<(), ControlError> {
    use std::sync::atomic::Ordering;
    // The permission check's last answer, at most 2 s old. When it says
    // something is missing, look again off the UI thread: the user may have
    // just granted it, and the look can cost a window list.
    let mut missing = crate::mac::permissions::last().missing();
    if !missing.is_empty() {
        missing = cx
            .background_executor()
            .spawn(async { crate::mac::permissions::status().missing() })
            .await;
    }
    let mut reopen = crate::mac::permissions::NEEDS_REOPEN.load(Ordering::Relaxed);
    // macOS can apply the grant a moment after the first probe failed: look
    // again before sending the agent to the user.
    if missing.is_empty() && reopen {
        let works = cx
            .background_executor()
            .spawn(async { crate::mac::screenshot::can_capture() })
            .await;
        if works {
            crate::mac::permissions::NEEDS_REOPEN.store(false, Ordering::Relaxed);
            if let Some(shell) = crate::ui::shell::current() {
                let _ = shell.update(cx, |shell, cx| shell.capture_works(cx));
            }
            reopen = false;
        }
    }
    if missing.is_empty() && !reopen {
        return Ok(());
    }
    if let Some(shell) = crate::ui::shell::current() {
        let state = (missing.clone(), reopen);
        let _ = shell.update(cx, |shell, cx| shell.setup_for_agent(state, cx));
    }
    if missing.is_empty() {
        return Err(ControlError::with_code(
            "permission",
            "The user turned on Screen Recording, and macOS applies it only once Agent Screen reopens. Agent Screen has put its Settings window on the user's screen: tell the user to press Reopen Agent Screen there, then retry.",
        ));
    }
    let names: Vec<&str> = missing.iter().map(|p| p.english()).collect();
    Err(ControlError::with_code(
        "permission",
        format!(
            "Agent Screen is missing the macOS {} permission, and only the user can grant it. \
             Agent Screen has put its Settings window on the user's screen (also reachable from its \
             menu bar icon). Tell the user to press Turn On… beside it in that window, which opens \
             System Settings with a helper to add or switch on Agent Screen. Retry after that; until \
             then every call fails the same way.",
            names.join(" and ")
        ),
    ))
}

/// A display the request's Agent Session may use for `method`: one it
/// owns, and still live unless the method is about ending. The request
/// names its session with `sessionKey`, so one connection serves several
/// sessions (ADR 0016). An MCP server built before that names none; then
/// it is the last session that called createDisplay on the connection.
pub(super) fn usable(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    id: DisplayId,
    method: &str,
    cx: &mut AsyncApp,
) -> Result<(), ControlError> {
    let named = p.string("sessionKey").filter(|k| !k.is_empty());
    core.read_with(cx, |c, _| {
        let Some(d) = c.displays.get(id) else {
            // Gone or never there: the method's own lookup says which.
            return Ok(());
        };
        let mine = named.as_ref().or_else(|| c.sessions.get(&connection));
        let owner = d.owner.as_ref().map(|o| &o.session_key);
        let own = mine.is_some() && owner == mine;
        // An ended display says why to anyone, so an agent whose client
        // restarted its MCP server learns its earlier session ended (#326).
        if let Some(reason) = d.ended
            && (!own || !matches!(method, "endDisplay" | "waitForControl"))
        {
            return Err(ended_error(id, d.kind, reason, own));
        }
        if !own {
            return Err(ControlError::not_found(if d.is_user_display() {
                format!(
                    "screen {id} is attached to another session; call use_display once it is free"
                )
            } else if d.is_unheld() {
                // A display the user made: its windows are the user's, and
                // place_window takes or asks for them (ADR 0017).
                format!(
                    "display {id} ({}) is a display no agent session uses, such as one the user made; you can't act on it. To use a window on it, call place_window on your own display with the app's name: Agent Screen moves the window to your display or asks the user for it on a card, as the user's Autonomy Mode allows",
                    d.label()
                )
            } else {
                format!("display {id} belongs to another session; call create_display to get yours")
            }));
        }
        Ok(())
    })
}

/// A method's result as a reply; `return reply(...)` leaves a method early.
fn reply(value: Value) -> Reply {
    Ok(match value {
        Value::Object(map) => map,
        _ => Map::new(),
    })
}

// MARK: Methods

/// Whether `id` is an attached physical User Display (ADR 0032).
fn is_user_display(core: &Entity<Core>, id: DisplayId, cx: &AsyncApp) -> bool {
    core.read_with(cx, |c, _| {
        c.displays.get(id).is_some_and(|d| d.is_user_display())
    })
}

/// Logical point size of display `id`: live bounds for physical User Displays
/// (which may change resolution/scaling), recorded size for virtual displays.
fn display_size(core: &Entity<Core>, id: DisplayId, cx: &AsyncApp) -> (f64, f64) {
    if is_user_display(core, id, cx) {
        let bounds = cg::display_bounds(id);
        if bounds.width > 0.0 && bounds.height > 0.0 {
            return (bounds.width, bounds.height);
        }
    }
    core.read_with(cx, |c, _| c.displays.get(id).map(|d| (d.width, d.height)))
        .unwrap_or(DEFAULT_SIZE)
}

#[derive(Clone, Debug)]
struct DisplayBinding {
    id: DisplayId,
    kind: crate::model::DisplayKind,
    lifetime: u64,
    session: Option<String>,
    ended: Option<EndReason>,
}

fn display_binding(core: &Entity<Core>, id: DisplayId, cx: &AsyncApp) -> DisplayBinding {
    core.read_with(cx, |c, _| {
        c.displays
            .get(id)
            .map(|d| DisplayBinding {
                id,
                kind: d.kind,
                lifetime: d.lifetime,
                session: d.owner.as_ref().map(|o| o.session_key.clone()),
                ended: d.ended,
            })
            .unwrap_or(DisplayBinding {
                id,
                kind: crate::model::DisplayKind::Virtual,
                lifetime: 0,
                session: None,
                ended: None,
            })
    })
}

fn live_user_display_guard_in(c: &Core, binding: &DisplayBinding) -> Result<(), ControlError> {
    let still_live = c.displays.get(binding.id).is_some_and(|d| {
        d.is_user_display()
            && d.is_live()
            && d.lifetime == binding.lifetime
            && binding
                .session
                .as_deref()
                .is_none_or(|s| d.session() == Some(s))
    });
    if !still_live {
        let reason = c
            .displays
            .ended_reason_for_lifetime(binding.id, binding.lifetime)
            .unwrap_or(EndReason::Finished);
        return Err(ended_error(
            binding.id,
            crate::model::DisplayKind::User,
            reason,
            true,
        ));
    }
    if !crate::autonomy::user_displays() {
        return Err(ControlError::with_code(
            "disabled",
            "Access to the user's screens was turned off. Tell the user to enable \"Allow agents on your screens\" in Agent Screen Settings, then call use_display again.",
        ));
    }
    Ok(())
}

fn live_user_display_guard(
    core: &Entity<Core>,
    binding: &DisplayBinding,
    cx: &AsyncApp,
) -> Result<(), ControlError> {
    core.read_with(cx, |c, _| live_user_display_guard_in(c, binding))
}

/// Re-verify that a physical User Display attachment is still live and that
/// Protected App policy permits reading `pid` (without requiring the window to
/// remain on screen, so `wait_for_change` can still report `windowClosed` /
/// `windowLeft`).
async fn authorize_user_display_pid_read(
    core: &Entity<Core>,
    binding: &DisplayBinding,
    pid: i32,
    cx: &AsyncApp,
) -> Result<(), ControlError> {
    live_user_display_guard(core, binding, cx)?;
    let protected = off(cx, move || crate::autonomy::is_protected_pid_raw(pid)).await;
    live_user_display_guard(core, binding, cx)?;
    if let Err(why) = agent_screen_model::direct_input::authorize_user_display_read(
        protected,
        crate::autonomy::unrestricted(),
    ) {
        return Err(ControlError::with_code("blocked", why));
    }
    Ok(())
}

/// Re-verify that a physical User Display attachment is still live (same
/// lifetime and owner), that `target` still sits on that display, and that
/// Protected App policy permits reading it. Called before AND after blocking
/// AX reads so revoked access never caches or returns freshly captured data.
async fn verify_user_display_window_read(
    core: &Entity<Core>,
    binding: &DisplayBinding,
    target: WindowTarget,
    cx: &AsyncApp,
) -> Result<(), ControlError> {
    live_user_display_guard(core, binding, cx)?;
    let id = binding.id;
    let (on_screen, protected) = off(cx, move || {
        let on_screen = windows::on_user_display(id)
            .iter()
            .any(|w| w.target == target);
        let protected = crate::autonomy::is_protected_pid_raw(target.pid);
        (on_screen, protected)
    })
    .await;
    live_user_display_guard(core, binding, cx)?;
    if !on_screen {
        return Err(ControlError::not_found(
            "the window is no longer on this User Display",
        ));
    }
    if let Err(why) = agent_screen_model::direct_input::authorize_user_display_read(
        protected,
        crate::autonomy::unrestricted(),
    ) {
        return Err(ControlError::with_code("blocked", why));
    }
    Ok(())
}

async fn hit_user_display_at(
    at: (f64, f64),
    cx: &AsyncApp,
) -> Result<Option<agent_screen_model::direct_input::EndpointPids>, ControlError> {
    let (hit, front_self) = off(cx, move || {
        let me = std::process::id() as i32;
        let hit = cg::user_display_hit_at(at).map(|h| {
            let pids = if h.owner_known {
                Some(crate::loan::resolve_user_display_target(at, h.target).0)
            } else {
                None
            };
            (h, pids)
        });
        (hit, app::frontmost_pid() == Some(me))
    })
    .await;
    match hit {
        Some((h, _)) if h.is_self_ui => Err(ControlError::with_code(
            "blocked",
            "cannot send direct input to Agent Screen's own window",
        )),
        Some((h, Some(pids))) if h.owner_known => Ok(Some(pids)),
        Some(_) => {
            if front_self {
                return Err(ControlError::with_code(
                    "blocked",
                    "cannot send direct input to Agent Screen's own window",
                ));
            }
            if !crate::autonomy::unrestricted() {
                return Err(ControlError::with_code(
                    "blocked",
                    "cannot verify which app owns the menu bar or system area under the point while No restrictions is off",
                ));
            }
            Ok(None)
        }
        None => {
            if !crate::autonomy::unrestricted() {
                return Err(ControlError::with_code(
                    "blocked",
                    "cannot verify which app owns the target under the point while No restrictions is off",
                ));
            }
            Ok(None)
        }
    }
}

async fn direct_keyboard_target_pid(
    cx: &AsyncApp,
) -> Result<Option<agent_screen_model::direct_input::EndpointPids>, ControlError> {
    let pid = off(cx, app::frontmost_pid).await;
    if pid == Some(std::process::id() as i32) {
        return Err(ControlError::with_code(
            "blocked",
            "cannot send direct keyboard input to Agent Screen's own window",
        ));
    }
    Ok(pid.map(agent_screen_model::direct_input::EndpointPids::host_only))
}

fn physical_display_name(id: DisplayId, main_id: DisplayId) -> String {
    MainThreadMarker::new()
        .and_then(|mtm| app::screen_name(id, mtm))
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| {
            if id == main_id {
                "Main Display".into()
            } else {
                format!("Display {id}")
            }
        })
}

fn collect_physical_screens(
    core: &Entity<Core>,
    cx: &AsyncApp,
) -> Vec<agent_screen_model::physical_display::PhysicalScreen> {
    let main_id = cg::main_display();
    cg::physical_displays()
        .into_iter()
        .map(|id| {
            let bounds = cg::display_bounds(id);
            let name = physical_display_name(id, main_id);
            let attached = core.read_with(cx, |c, _| {
                c.displays
                    .get(id)
                    .is_some_and(|d| d.is_user_display() && !d.is_ended())
            });
            agent_screen_model::physical_display::PhysicalScreen {
                id,
                name,
                is_main: id == main_id,
                width: bounds.width,
                height: bounds.height,
                attached,
            }
        })
        .collect()
}

fn screens_json(screens: &[agent_screen_model::physical_display::PhysicalScreen]) -> Vec<Value> {
    screens
        .iter()
        .map(|s| {
            json!({
                "screenId": s.id,
                "name": s.name,
                "isMain": s.is_main,
                "width": s.width.round() as i64,
                "height": s.height.round() as i64,
                "attached": s.attached,
            })
        })
        .collect()
}

/// `use_display` while "Allow agents on your screens" is off.
fn user_displays_off() -> ControlError {
    ControlError::with_code(
        "disabled",
        "Access to the user's screens is off. Tell the user to enable \"Allow agents on your screens\" in Agent Screen Settings or under Autonomy in the menu bar icon, then call use_display again.",
    )
}

async fn use_display(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    if !crate::autonomy::user_displays() {
        return Err(user_displays_off());
    }
    let session_key = p
        .string("sessionKey")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ControlError::invalid("sessionKey is required"))?;
    if core.read_with(cx, |c, _| c.closed.contains(&connection)) {
        return Err(ControlError::failed("the connection closed"));
    }
    core.update(cx, |c, _| {
        c.sessions.insert(connection, session_key.clone());
    });
    let screens = collect_physical_screens(core, cx);
    let selector = agent_screen_model::physical_display::Selector {
        screen: p.string("screen"),
        screen_id: p
            .int("screenId")
            .or_else(|| p.int("displayId"))
            .map(|id| id as DisplayId),
    };
    let chosen = agent_screen_model::physical_display::select(&screens, &selector)
        .map_err(|err| {
            if err.is_invalid() {
                ControlError::invalid(err.message())
            } else {
                ControlError::not_found(err.message())
            }
        })?
        .clone();
    let id = chosen.id;
    let name = chosen.name.clone();
    let size = (chosen.width, chosen.height);
    let scale = shot_scale(size);
    let title = p.string("title").unwrap_or_else(|| name.clone());
    let purpose = super::turn::purpose_arg(p.0)?;
    let expect_secs = super::turn::expect_seconds_arg(p.0)?;
    let owner = Owner {
        session_key,
        client: p.string("client").unwrap_or_else(|| "Agent".into()),
        title,
        connection,
    };
    let reused = core
        .update(cx, |c, cx| {
            c.attach_user_display(id, name.clone(), size, owner, purpose, expect_secs, cx)
        })
        .map_err(ControlError::failed)?;
    let updated_screens = collect_physical_screens(core, cx);
    let mode = crate::autonomy::mode();
    Ok(json!({
        "displayId": id,
        "displayKind": "user",
        "name": name,
        "isMain": chosen.is_main,
        "width": chosen.width.round() as i64,
        "height": chosen.height.round() as i64,
        "scale": scale,
        "reused": reused,
        "autonomyMode": mode.as_str(),
        "screens": screens_json(&updated_screens),
        "note": "Attached to the user's physical screen. Coordinates cover the full screen including the menu bar and system dialogs. All pointer, keyboard, and mutating act_on_element actions use real input through the Input Queue under Autonomy Mode (Ask prompts the user; Auto runs when hands are at rest; YOLO runs immediately; user movement, key press, or Control-Option-Command-Period stops input). Keyboard input goes to the focused window on this screen; clipboard shortcuts work normally. Input on a macOS prompt or a Protected App waits for the user's Allow on its card in every mode, and that Allow covers that one action; password fields are refused. While the user's No restrictions is on, none of these blocks apply. launch_app, place_window, set_disposition, window_access, request_control, record_display, and left_mouse_down/left_mouse_up are not supported here. Call end_display to detach without closing or moving any window.",
    }))
}

/// Resolve queue intent for an action on display `id`: per-call `purpose` /
/// `expect_secs` win, falling back to the intent declared on `use_display` (#412).
pub(super) fn resolve_queue_intent(
    c: &Core,
    id: DisplayId,
    purpose: Option<&str>,
    expect_secs: Option<u64>,
) -> (Option<String>, Option<u64>) {
    let display = c.displays.get(id);
    let resolved_purpose = purpose
        .map(String::from)
        .or_else(|| display.and_then(|d| d.purpose.clone()));
    let resolved_expect = expect_secs.or_else(|| display.and_then(|d| d.expect_secs));
    (resolved_purpose, resolved_expect)
}

#[allow(clippy::too_many_arguments)]
async fn queued_direct_input(
    core: &Entity<Core>,
    connection: u64,
    binding: &DisplayBinding,
    p: &Args<'_>,
    operation: String,
    reason: String,
    target_pids: Option<agent_screen_model::direct_input::EndpointPids>,
    action: crate::input_queue::DirectAction,
    cx: &mut AsyncApp,
) -> Reply {
    let id = binding.id;
    let element_token = match &action {
        crate::input_queue::DirectAction::Element { token, .. } => Some(*token),
        _ => None,
    };
    let release_on_err = |token: Option<u64>| {
        if let Some(token) = token {
            crate::loan::release_direct_element(token);
        }
    };
    let purpose = match super::turn::purpose_arg(p.0) {
        Ok(v) => v,
        Err(err) => {
            release_on_err(element_token);
            return Err(err);
        }
    };
    let expect_secs = match super::turn::expect_seconds_arg(p.0) {
        Ok(v) => v,
        Err(err) => {
            release_on_err(element_token);
            return Err(err);
        }
    };
    if let Err(err) = live_user_display_guard(core, binding, cx) {
        release_on_err(element_token);
        return Err(err);
    }
    let area = cg::display_bounds(id);
    let display_name = core.read_with(cx, |c, _| {
        c.displays
            .get(id)
            .map(|d| d.name.clone())
            .unwrap_or_else(|| format!("Display {id}"))
    });
    // A Protected App target (a drag's destination included) or a macOS
    // prompt on screen: only the user's Allow on the card runs it.
    let drag_to = match &action {
        crate::input_queue::DirectAction::Drag { to, .. } => Some(*to),
        _ => None,
    };
    let (to_pids, needs_allow) = off(cx, move || {
        let protected = |pids: Option<agent_screen_model::direct_input::EndpointPids>| {
            pids.is_some_and(|p| p.involves(crate::autonomy::is_protected_pid_raw))
        };
        let to_resolved = drag_to
            .and_then(|pt| cg::user_display_hit_at(pt).map(|h| (pt, h)))
            .filter(|(_, h)| h.owner_known)
            .map(|(pt, h)| crate::loan::resolve_user_display_target(pt, h.target));
        let to_pids = to_resolved.map(|(pids, _)| pids);
        let to_protected = to_resolved.is_some_and(|(_, prot)| prot);
        let (_, prompt, _) = crate::mac::activity::live_guards();
        let needs_allow = agent_screen_model::direct_input::needs_user_allow(
            protected(target_pids) || to_protected,
            prompt,
            crate::autonomy::unrestricted(),
        );
        (to_pids, needs_allow)
    })
    .await;
    let plan = crate::input_queue::Plan::Direct(crate::input_queue::Direct {
        area,
        display_name,
        target_pids,
        to_pids,
        action,
        needs_allow,
    });
    let (owner, request) = match core.update(cx, |c, cx| {
        live_user_display_guard_in(c, binding)?;
        let owner = c
            .input_queue
            .owner(id, connection)
            .map_err(ControlError::invalid)?;
        let req = c
            .input_queue
            .submit(owner.clone(), operation, reason, Some(plan))
            .map_err(ControlError::invalid)?;
        let (eff_purpose, eff_expect) =
            resolve_queue_intent(c, id, purpose.as_deref(), expect_secs);
        if eff_purpose.is_some() || eff_expect.is_some() {
            c.input_queue
                .set_intent(&owner, req, eff_purpose.as_deref(), eff_expect);
        }
        for tok in c.input_queue.drain_retired_element_tokens() {
            crate::loan::release_direct_element(tok);
        }
        cx.notify();
        Ok((owner, req))
    }) {
        Ok(pair) => pair,
        Err(err) => {
            release_on_err(element_token);
            return Err(err);
        }
    };
    let params = json!({ "displayId": id, "action": "wait", "requestId": request, "timeout": 60 });
    let state = input_queue_action_as(
        core,
        connection,
        &Args(params.as_object().expect("queue params")),
        true,
        cx,
    )
    .await?;
    let r = &state["requests"][0];
    let ran = match r["state"].as_str() {
        Some("completed") => true,
        Some("stopped") if r["stopReason"] != "Replaced" && r["stopReason"] != "Withdrawn" => false,
        state_now => {
            let next = if state_now == Some("declined") {
                "The user declined this input on their screen. Ask the user or call request_help."
            } else {
                "Input on the user's physical display runs through the Input Queue once allowed (or in Auto when hands are at rest). Retry to wait again, or use input_queue to inspect or withdraw it."
            };
            return Err(ControlError::input_pending(
                format!(
                    "Input on the user's screen waits in the Input Queue. Status: {state}. {}{next}",
                    mode_note(&state),
                ),
                state.get("queue").and_then(Value::as_array).cloned(),
            ));
        }
    };
    core.update(cx, |c, cx| {
        c.input_queue.loan_done(&owner, request);
        cx.notify();
    });
    if ran {
        return reply(json!({
            "route": "real_input",
            "requestId": request,
            "timing": r["timing"],
        }));
    }
    let why = r["failure"]
        .as_str()
        .unwrap_or("the input stopped before finishing");
    Err(ControlError::failed(format!(
        "Input on the user's screen did not complete: {why}. Take a screenshot before retrying."
    )))
}

#[allow(clippy::too_many_arguments)]
async fn user_element_action(
    core: &Entity<Core>,
    connection: u64,
    binding: &DisplayBinding,
    p: &Args<'_>,
    window: WindowTarget,
    element_num: u64,
    action: &str,
    element: &ax::Element,
    value: Option<String>,
    cx: &mut AsyncApp,
) -> Reply {
    use agent_screen_model::direct_input::{
        ElementOpKind, classify_element_action, element_operation_token,
    };

    let id = binding.id;
    let Some(kind) = classify_element_action(action) else {
        return Err(ControlError::invalid(format!("unknown action {action}")));
    };
    // Password fields stay out while No restrictions is off, whatever the
    // action: macOS Secure Input doesn't cover every web password field.
    let e = ax::Sendable(element.clone());
    let secure_field = off(cx, move || ax::is_secure_field(e.get())).await;
    if let Err(why) = agent_screen_model::direct_input::authorize_element(
        secure_field,
        crate::autonomy::unrestricted(),
    ) {
        return Err(ControlError::with_code("blocked", why));
    }
    let e = ax::Sendable(element.clone());
    if kind == ElementOpKind::ReadOnly {
        verify_user_display_window_read(core, binding, window, cx).await?;
        let (val, sel) = off(cx, move || {
            let e = e.get();
            (
                ax::string_attribute(e, "AXValue"),
                ax::string_attribute(e, "AXSelectedText"),
            )
        })
        .await;
        verify_user_display_window_read(core, binding, window, cx).await?;
        if val.is_none() && sel.is_none() {
            return Err(ControlError::not_found("the element has no text to read"));
        }
        return reply(json!({ "text": val, "selected": sel.filter(|s| !s.is_empty()) }));
    }
    if matches!(action, "set_value" | "insert_text") && value.is_none() {
        return Err(ControlError::invalid(format!(
            "value is required for {action}"
        )));
    }
    let token = crate::loan::stash_direct_element(element.clone());
    let op = element_operation_token(id, window.window_id, action, element_num, value.as_deref());
    queued_direct_input(
        core,
        connection,
        binding,
        p,
        op,
        format!("Act on element ({action}) on the user's screen"),
        Some(agent_screen_model::direct_input::EndpointPids::host_only(
            window.pid,
        )),
        crate::input_queue::DirectAction::Element {
            token,
            window,
            element: element_num,
            action: action.to_string(),
            value,
        },
        cx,
    )
    .await
}

async fn create_display(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let session_key = p
        .string("sessionKey")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ControlError::invalid("sessionKey is required"))?;
    if core.read_with(cx, |c, _| c.closed.contains(&connection)) {
        return Err(ControlError::failed("the connection closed"));
    }
    core.update(cx, |c, _| {
        c.sessions.insert(connection, session_key.clone());
    });
    let asked = (p.number("width"), p.number("height"));
    // Another display for the session, beside the ones it has (ADR 0016).
    let new = p.flag("new");
    let orphans = orphans_param(p);
    if !new && let Some(existing) = reuse(core, connection, &session_key, &orphans, asked, cx) {
        return Ok(existing);
    }
    if new && let Err(cap) = core.read_with(cx, |c, _| c.displays.sessions.may_add(&session_key)) {
        return Err(ControlError::failed(cap.message()));
    }
    let width = asked
        .0
        .unwrap_or(DEFAULT_SIZE.0)
        .clamp(640.0, 2560.0)
        .round();
    let height = asked
        .1
        .unwrap_or(DEFAULT_SIZE.1)
        .clamp(480.0, 1600.0)
        .round();
    let clamped =
        asked.0.is_some_and(|a| a.round() != width) || asked.1.is_some_and(|a| a.round() != height);
    // The model numbers a second display's title as it joins.
    let title = p.string("title").unwrap_or_else(|| "Untitled".into());
    let owner = Owner {
        session_key,
        client: p.string("client").unwrap_or_else(|| "Agent".into()),
        title,
        connection,
    };
    // Where the user's AeroSpace workspaces are, so the guard can put back
    // any the new display takes. With ignored-monitors it takes none.
    // Note where the user's workspaces are while no Agent Display can have
    // taken one. Whether AeroSpace leaves the new display alone shows only
    // once it exists.
    cx.background_executor()
        .spawn(async move {
            if !crate::mac::aerospace::ignores_now()
                && let Some(aerospace) = crate::mac::aerospace::AeroSpace::current()
            {
                aerospace.remember_before_first();
            }
        })
        .await;
    let started = Instant::now();
    // A spare of this size costs macOS nothing; a new display is a
    // reconfiguration every app handles, so agents get only so many.
    // A spare of another size takes this one: a mode change, where a new
    // display would add one more for every later display change to cost.
    let (made, name) = match crate::core::make_display(core, (width, height), cx).await {
        Ok(Some((handle, name))) => (Some(handle), name),
        Ok(None) => (None, String::new()),
        Err(why) => return Err(ControlError::failed(why)),
    };
    // The session may have closed, got a display from a parallel call, or
    // reached its cap from one, while macOS made this one: then this one
    // goes.
    let key = owner.session_key.clone();
    let raced = core.read_with(cx, |c, _| {
        if c.closed.contains(&connection) {
            Some(Err(ControlError::failed("the connection closed")))
        } else if new {
            c.displays
                .sessions
                .may_add(&key)
                .err()
                .map(|cap| Err(ControlError::failed(cap.message())))
        } else {
            None
        }
    });
    if let Some(answer) = raced {
        drop(made);
        return answer;
    }
    // A parallel call made the session's display meanwhile: reuse it as a
    // call after it would, orphans and all.
    if !new && let Some(existing) = reuse(core, connection, &key, &orphans, asked, cx) {
        drop(made);
        return Ok(existing);
    }
    let reply = core
        .update(cx, |c, cx| {
            let id = c.adopt(made?, name, (width, height), Some(owner), cx)?;
            adopt_orphans(c, &key, id, &orphans);
            c.displays.get(id).map(|d| {
                let mut reply = describe(d, false);
                if clamped {
                    reply["note"] = json!(format!(
                        "sizes run from 640×480 to 2560×1600; made it {width}×{height}"
                    ));
                }
                reply
            })
        })
        .ok_or_else(|| {
            ControlError::failed(crate::mac::display::creation_refusal().unwrap_or_else(|| {
                "macOS could not create a virtual display at a verified safe position. No Agent Display was assigned.".into()
            }))
        })?;
    // Answer once the display is where it stays, so a first screenshot
    // shows only the display.
    let id = reply["displayId"].as_u64().unwrap_or_default() as DisplayId;
    let created = started.elapsed().as_millis();
    // Windows macOS put back on the display, of apps adopted above: claimed
    // before AeroSpace takes them for the user's, a second after they show.
    if !orphans.is_empty() {
        let started = core.read_with(cx, |c, _| {
            c.displays
                .get(id)
                .map(|d| d.started.clone())
                .unwrap_or_default()
        });
        off(cx, move || {
            for w in windows::on_display(id) {
                if started.contains(&w.target.pid) {
                    crate::mac::claims::claim(w.target.window_id, id);
                }
            }
        })
        .await;
    }
    // Adoption already verified the position; there is no timeout that
    // can turn a failed parking attempt into a successful reply.
    // Stock AeroSpace may show one of the user's workspaces on the new
    // display until the shell's guard moves it back; their windows must
    // not reach the agent.
    let tucked = started.elapsed().as_millis();
    let screen = MainThreadMarker::new().and_then(|mtm| app::screen_name(id, mtm));
    // Read AeroSpace's state now that the display exists: the user may have
    // started, quit or reconfigured it since Agent Screen last looked.
    let aerospace_takes = cx
        .background_executor()
        .spawn(async move {
            use crate::mac::aerospace;
            aerospace::ignoring_with_display().is_some_and(|i| i != aerospace::Ignoring::Yes)
        })
        .await;
    if let Some(screen) = screen.filter(|_| aerospace_takes) {
        for _ in 0..30 {
            let clear = cx
                .background_executor()
                .spawn({
                    let screen = screen.clone();
                    async move {
                        let Some(aerospace) = crate::mac::aerospace::AeroSpace::current() else {
                            return true;
                        };
                        aerospace
                            .visible_windows_on(&screen)
                            .ok()
                            .is_none_or(|windows| windows.is_empty())
                    }
                })
                .await;
            if clear {
                break;
            }
            cx.background_executor()
                .timer(Duration::from_millis(100))
                .await;
        }
    }
    let on_new = off(cx, move || windows::on_display(id)).await;
    if !on_new.is_empty() {
        let targets: Vec<WindowTarget> = on_new.iter().map(|w| w.target).collect();
        let unowned = core.update(cx, |c, _| {
            c.displays.reconcile_new_display_windows(id, &targets)
        });
        if !unowned.is_empty() {
            off(cx, move || {
                for w in on_new {
                    if unowned.contains(&w.target) {
                        crate::core::evacuate_window_to_user(w.target, &w.app, id, "new display");
                    }
                }
            })
            .await;
        }
    }
    log::debug!(
        "createDisplay {id}: created {created} ms, parked {tucked} ms, clear of the user's workspaces {} ms",
        started.elapsed().as_millis()
    );
    Ok(reply)
}

/// createDisplay's `adoptGroups`: the apps the session started on displays
/// that ended when the app quit, by the display they were on. An MCP
/// server built before ADR 0016 sends only `adopt`, bare pids, which go to
/// the display this call makes or reuses.
fn orphans_param(p: &Args) -> Vec<Orphans> {
    let pids = |v: &Value| -> Vec<i32> {
        v.as_array()
            .map(|pids| {
                pids.iter()
                    .filter_map(Value::as_i64)
                    .filter_map(|pid| i32::try_from(pid).ok().filter(|p| *p > 0))
                    .collect()
            })
            .unwrap_or_default()
    };
    // `adoptGroups` names the display each group was on; `adopt` is the
    // same pids flat, for an app older than ADR 0016 (ADR 0005).
    if let Some(groups) = p.0.get("adoptGroups").and_then(Value::as_array) {
        return groups
            .iter()
            .filter_map(Value::as_object)
            .map(|group| Orphans {
                display: group
                    .get("display")
                    .and_then(Value::as_u64)
                    .and_then(|d| DisplayId::try_from(d).ok())
                    .unwrap_or_default(),
                pids: group.get("pids").map(pids).unwrap_or_default(),
            })
            .collect();
    }
    let bare = p.0.get("adopt").map(pids).unwrap_or_default();
    if bare.is_empty() {
        return Vec::new();
    }
    vec![Orphans {
        display: 0,
        pids: bare,
    }]
}

/// Give the session's orphaned apps to its displays (`session::adoption`):
/// each to the display it was on when that one was made again, otherwise
/// to `id`. A pid a display already holds, or one no longer running, stays
/// out. Orphans arrive only from the asking session's own MCP record, so
/// another session's apps never come here.
fn adopt_orphans(c: &mut Core, key: &str, id: DisplayId, orphans: &[Orphans]) {
    if orphans.is_empty() {
        return;
    }
    let live = c.displays.of_session(key);
    let given = {
        let displays = &c.displays;
        agent_screen_model::session::adoption(orphans, &live, id, |pid| {
            displays.list.iter().any(|d| d.started.contains(&pid))
                || unsafe { libc::kill(pid, 0) } != 0
        })
    };
    for (display, pid) in given {
        if let Some(d) = c.displays.get_mut(display) {
            log::info!("display {display}: adopts app {pid}, started on an earlier connection");
            d.started.insert(pid);
        }
    }
}

/// The Window Turns the session's windows had when the app quit, on the
/// display that adopted each window's app (ADR 0030), and any return of
/// another session's that waited for this session to be back.
fn restore_turns(core: &Entity<Core>, id: DisplayId, p: &Args, cx: &mut AsyncApp) {
    let turns: Vec<window_turn::Saved> =
        p.0.get("turns")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|t| {
                Some(window_turn::Saved {
                    holder: id,
                    window: u32::try_from(t["window"].as_u64()?).ok()?,
                    pid: i32::try_from(t["pid"].as_i64()?).ok()?,
                    app: t["app"].as_str().unwrap_or_default().to_string(),
                    turn: t["turn"].as_str().and_then(window_turn::Turn::parse)?,
                    from: t["from"].as_str().map(str::to_string),
                    purpose: t["purpose"].as_str().map(str::to_string),
                })
            })
            .collect();
    let (restored, resolved) = core.update(cx, |c, cx| {
        let now = c.elapsed_ms();
        let key = c
            .displays
            .get(id)
            .and_then(|d| d.session())
            .map(str::to_string);
        let restored = match key {
            Some(key) if !turns.is_empty() => c.displays.turn_restore(&key, &turns, now),
            _ => 0,
        };
        let resolved = c.displays.turn_resolve(now);
        cx.notify();
        (restored, resolved)
    });
    if restored > 0 {
        log::info!("display {id}: {restored} window turn(s) restored from before the restart");
    }
    if restored > 0 || resolved {
        super::turn::kick(core, cx);
    }
}

/// createDisplay without `new` for a session with a live display: its
/// latest, which adopts the session's orphans, with a note naming the
/// session's displays when it has several. None when it has none.
fn reuse(
    core: &Entity<Core>,
    connection: u64,
    key: &str,
    orphans: &[Orphans],
    asked: (Option<f64>, Option<f64>),
    cx: &mut AsyncApp,
) -> Option<Value> {
    let (mut existing, (w, h)) = core.update(cx, |c, cx| {
        let now_ms = c.elapsed_ms();
        let id = c.reuse_session_display(connection, key, now_ms)?;
        adopt_orphans(c, key, id, orphans);
        cx.notify();
        let d = c.displays.get(id)?;
        Some((describe(d, true), (d.width, d.height)))
    })?;
    let mut notes = Vec::new();
    if asked.0.is_some_and(|a| a.round() != w) || asked.1.is_some_and(|a| a.round() != h) {
        notes.push(format!(
            "this session already has a {w}×{h} display, reused as is; end_display first for another size, or pass new: true for another display"
        ));
    }
    let id = existing["displayId"].as_u64().unwrap_or_default() as DisplayId;
    if let Some(several) = core.read_with(cx, |c, _| session_displays(c, key, id)) {
        existing["displays"] = several.0;
        notes.push(several.1);
    }
    if !notes.is_empty() {
        existing["note"] = json!(notes.join(". "));
    }
    Some(existing)
}

/// The session's live displays and a note naming them, when it has more
/// than one: which one a create_display without `new` reused.
fn session_displays(c: &Core, key: &str, reused: DisplayId) -> Option<(Value, String)> {
    let ids = c.displays.of_session(key);
    if ids.len() < 2 {
        return None;
    }
    let list: Vec<Value> = ids
        .iter()
        .filter_map(|&id| c.displays.get(id))
        .map(|d| json!({ "displayId": d.id, "label": d.label() }))
        .collect();
    let named: Vec<String> = ids
        .iter()
        .filter_map(|&id| c.displays.get(id))
        .map(|d| format!("{} ({})", d.id, d.label()))
        .collect();
    Some((
        json!(list),
        format!(
            "this session has {} displays: {}. Reused {reused}, the latest; pass new: true for another one, and use each display_id for the display you mean",
            ids.len(),
            named.join(", ")
        ),
    ))
}

fn describe<H>(d: &crate::model::Display<H>, reused: bool) -> Value {
    let mut out = json!({
        "displayId": d.id,
        "width": d.width as i64,
        "height": d.height as i64,
        "scale": shot_scale((d.width, d.height)),
        "label": d.label(),
        "reused": reused,
        // This app takes `new` and `adoptGroups` (ADR 0016). An MCP server
        // refuses `new` against an app whose reply lacks it.
        "multiDisplay": true
    });
    if let Some(url) = crate::web::preview_url(d.id) {
        out["preview_url"] = json!(url);
    }
    out
}

struct EncodedShot {
    data: String,
    mime_type: &'static str,
    width: usize,
    height: usize,
}

impl EncodedShot {
    fn into_json(self) -> Value {
        json!({
            "data": self.data,
            "mimeType": self.mime_type,
            "width": self.width,
            "height": self.height,
        })
    }
}

fn encode_shot(shot: screenshot::Shot) -> EncodedShot {
    EncodedShot {
        data: base64::engine::general_purpose::STANDARD.encode(&shot.data),
        mime_type: shot.mime_type,
        width: shot.width,
        height: shot.height,
    }
}

/// Note the windows the user made in the display's apps, which the kept
/// catches left alone.
fn sync_user_made(c: &mut Core, id: DisplayId) {
    let made: Vec<u32> = c
        .kept_catches
        .iter()
        .filter(|(display, _)| *display == id)
        .flat_map(|(_, k)| k.skipped())
        .collect();
    if let Some(d) = c.displays.get_mut(id) {
        d.user_made.extend(made);
    }
}

/// Windows of the agent's apps left on the user's screen because both the
/// user and the agent had just acted, or neither, not reported before.
/// `placeable` says whether place_window takes it: it does for apps the
/// agent started; others need a handover.
fn undecided_strays(c: &mut Core, id: DisplayId) -> Vec<Value> {
    sync_user_made(c, id);
    let fresh: Vec<u32> = c
        .kept_catches
        .iter()
        .filter(|(display, _)| *display == id)
        .flat_map(|(_, k)| k.undecided())
        .chain(
            c.left_alone
                .iter()
                .filter(|(display, _)| *display == id)
                .map(|(_, w)| *w),
        )
        .filter(|w| !c.told.contains(&(id, *w)))
        .collect();
    c.left_alone.retain(|(display, _)| *display != id);
    // Most screenshots have nothing to report: skip the window list.
    if fresh.is_empty() {
        return Vec::new();
    }
    let Some(d) = c.displays.get(id) else {
        return Vec::new();
    };
    let shown = windows::all();
    let mut out = Vec::new();
    for window in fresh {
        if !c.told.insert((id, window)) {
            continue;
        }
        let Some(w) = shown.iter().find(|w| w.target.window_id == window) else {
            continue;
        };
        if d.returned.contains(&window) || d.user_made.contains(&window) {
            continue;
        }
        // Moved onto an Agent Display meanwhile, by a catch or a handover.
        if c.displays
            .virtual_displays()
            .any(|a| cg::display_bounds(a.id).contains(w.bounds.mid()))
        {
            continue;
        }
        out.push(json!({
            "windowId": window,
            "app": w.app,
            "placeable": d.is_stray(w.target, false),
        }));
    }
    out
}

/// Name in a screenshot's result the windows an action may have opened that
/// stayed on the user's screen.
/// What the last background click on display `id` showed about its app's
/// pop-ups, told once, with the reply that follows the click: a pop-up
/// that opened and closed at once, or one the app put at the user's
/// pointer (ADR 0028). Main thread.
fn add_popup_note(id: DisplayId, result: &mut Value) {
    if let Some(note) = crate::mac::popups::take_note(id) {
        log::info!("popups: display {id}: the reply says {note:?}");
        result["popupNote"] = json!(note.text());
    }
}

fn add_strayed(core: &Entity<Core>, id: DisplayId, result: &mut Value, cx: &mut AsyncApp) {
    let strayed = core.update(cx, |c, _| undecided_strays(c, id));
    if !strayed.is_empty() {
        result["strayed"] = json!(strayed);
    }
}

/// Whether a kept catch on the display left this window alone as nobody's
/// for sure.
fn undecided(c: &Core, id: DisplayId, window: u32) -> bool {
    c.kept_catches
        .iter()
        .any(|(display, k)| *display == id && k.undecided().contains(&window))
}

/// Whether a window that opened late is still the agent's to move: the
/// user hasn't taken its app back or made it themselves, and the catch
/// didn't leave it alone.
fn still_agents(
    core: &Entity<Core>,
    id: DisplayId,
    target: WindowTarget,
    cx: &mut AsyncApp,
) -> bool {
    core.update(cx, |c, _| {
        sync_user_made(c, id);
        !undecided(c, id, target.window_id)
            && c.displays
                .get(id)
                .is_some_and(|d| d.is_stray(target, false))
    })
}

/// Catch on display `to` the later windows of apps `pids`, which an ended
/// display of the session started and handed to `to` (ADR 0016).
pub fn catch_again(core: Entity<Core>, to: DisplayId, pids: Vec<i32>, cx: &mut App) {
    let screen = MainThreadMarker::new().and_then(|mtm| app::screen_name(to, mtm));
    cx.spawn(async move |cx: &mut AsyncApp| {
        for pid in pids {
            let catch = crate::mac::catch::Catch::start(pid, to, screen.clone(), None).await;
            keep_catch(&core, to, catch, cx);
        }
    })
    .detach();
}

/// Keep the catch on an app this display's session started, for as long
/// as the display lives. A running app's catch ends here: its later windows
/// may be the user's.
fn keep_catch(
    core: &Entity<Core>,
    id: DisplayId,
    catch: Option<crate::mac::catch::Catch>,
    cx: &mut AsyncApp,
) {
    let Some(catch) = catch else { return };
    catch.keep();
    core.update(cx, |c, _| {
        let ours = c
            .displays
            .get(id)
            .is_some_and(|d| d.started.contains(&catch.pid()));
        let kept = c.kept_catches.iter().any(|(_, k)| k.pid() == catch.pid());
        if ours && !kept {
            c.kept_catches.push((id, catch));
        }
    });
}

/// Windows of the apps launch_app started for this display that sit on no
/// Agent Display and no display's records, such as one that opened on the
/// user's screen before its catch was ready.
async fn strays(core: &Entity<Core>, id: DisplayId, cx: &mut AsyncApp) -> Vec<windows::Window> {
    let (displays, spares) = core.read_with(cx, |c, _| {
        (
            c.displays
                .virtual_displays()
                .map(|d| d.id)
                .collect::<Vec<_>>(),
            c.spare_ids(),
        )
    });
    // AeroSpace may answer late: off the main thread.
    let off_displays: Vec<(windows::Window, bool, crate::model::DisplayRole)> =
        off(cx, move || {
            let placed = windows::kept_on(&displays);
            windows::all()
                .into_iter()
                .filter(|w| w.layer == 0)
                .map(|w| {
                    let held = placed.contains(&w.target.window_id);
                    let role = if windows::on_any(&w.bounds, &spares) {
                        crate::model::DisplayRole::User
                    } else {
                        windows::display_role(&w)
                    };
                    (w, held, role)
                })
                .collect()
        })
        .await;
    core.update(cx, |c, _| {
        let own = c
            .displays
            .get(id)
            .and_then(|d| d.session())
            .map(|key| c.displays.of_session(key))
            .unwrap_or_else(|| vec![id]);
        for &display in &own {
            sync_user_made(c, display);
        }
        // The session's own records count as its strays once off its
        // displays; another session's records don't (ADR 0016).
        let recorded: std::collections::HashSet<u32> = c
            .displays
            .list
            .iter()
            .filter(|d| {
                d.id != id
                    && !own.contains(&d.id)
                    && cg::window_display_role(d.id) == crate::model::DisplayRole::Agent
            })
            .flat_map(|d| d.records.keys().copied())
            .collect();
        if c.displays.get(id).is_none() {
            return Vec::new();
        }
        off_displays
            .into_iter()
            .filter(|(w, held, role)| {
                c.displays.is_session_stray(
                    id,
                    w.target,
                    recorded.contains(&w.target.window_id),
                    *role,
                    *held,
                )
            })
            .map(|(w, _, _)| w)
            .collect()
    })
}

/// Apps' names and bundle ids, looked up once per pid.
#[derive(Default)]
struct AppIds(std::collections::HashMap<i32, (Option<String>, Option<String>)>);

impl AppIds {
    fn of(&mut self, pid: i32) -> &(Option<String>, Option<String>) {
        self.0
            .entry(pid)
            .or_insert_with(|| (app::name(pid), app::bundle_id(pid)))
    }
}

/// Whether `w` is the window an agent named for place_window: by id, or
/// by its app's owner name, name or bundle id (#133).
fn is_named(
    w: &windows::Window,
    wanted: Option<i64>,
    named: Option<&NamedApp>,
    ids: &mut AppIds,
) -> bool {
    match (wanted, named) {
        (Some(wanted), _) => w.target.window_id as i64 == wanted,
        (None, Some(named)) => {
            named.is_owner(&w.app) || {
                let (name, bundle_id) = ids.of(w.target.pid);
                named.is_app(&w.app, name.as_deref(), bundle_id.as_deref())
            }
        }
        (None, None) => false,
    }
}

/// Who has each of this app's Agent Displays, and its Display Label, as the
/// session using display `asking` sees them, read on the main thread for a
/// `not_found` worked out off it.
struct Holders(std::collections::HashMap<DisplayId, (Holder, String)>);

impl Holders {
    fn of(core: &Core, asking: DisplayId) -> Holders {
        let session = core.displays.get(asking).and_then(|d| d.session());
        Holders(
            core.displays
                .list
                .iter()
                .map(|d| (d.id, (d.holder(session), d.label())))
                .collect(),
        )
    }

    /// Who has the Agent Display owning `window_id` at `bounds` under the
    /// centralized ownership rule (`effective_agent_display`, ADR 0018), and
    /// its label when known or derivable from a cross-instance `0x5353` serial
    /// (#189, L10). Blocking.
    fn at_named(&self, window_id: u32, bounds: &Rect) -> (Holder, Option<String>) {
        let online = windows::online_display_areas();
        let recorded = windows::recorded_owner(window_id);
        let Some((id, _)) =
            agent_screen_model::arrangement::effective_agent_display(bounds, &online, recorded)
        else {
            return (Holder::Other, None);
        };
        if let Some((h, label)) = self.0.get(&id) {
            return (*h, Some(label.clone()));
        }
        if cg::is_agent_screen(id) {
            let serial = cg::serial(id);
            let label = if serial > 0 {
                format!("display {id} [serial {serial}, another Agent Screen instance]")
            } else {
                format!("display {id} [another Agent Screen instance]")
            };
            return (Holder::Other, Some(label));
        }
        (Holder::Other, None)
    }
}

/// The user's document windows that match and that place_window brings
/// onto a display itself, since the user can't see them where they are
/// (#221, #413): minimized, hidden with their app, or on another Space,
/// best first. Those `bring_out::plan` refuses, as the front app's minimized
/// window, are left out; when that leaves none, why. Blocking.
fn put_away_candidates(
    wanted: Option<i64>,
    matcher: Option<&NamedApp>,
) -> Result<Vec<(windows::Window, Option<String>)>, BringOutRefusal> {
    let mut ids = AppIds::default();
    let away = windows::put_away(|w| {
        w.layer == 0
            && windows::display_role(w).accepts_window_request()
            && is_named(w, wanted, matcher, &mut ids)
    });
    let keys: Vec<(u32, PutAway)> = away
        .iter()
        .map(|(w, why)| (w.target.window_id, *why))
        .collect();
    let mut refused = None;
    let mut out = Vec::new();
    for i in agent_screen_model::bring_out::preference(&keys) {
        let (w, why) = (&away[i].0, away[i].1);
        let allowed = match why {
            PutAway::Minimized | PutAway::Hidden => agent_screen_model::bring_out::plan(
                why == PutAway::Minimized,
                &windows::app_state(w.target, None),
            )
            .map(|_| ()),
            // Whether it comes on screen on the display's Space shows only
            // once it moves (`windows::from_other_space_if`).
            _ => Ok(()),
        };
        match allowed {
            Ok(()) => out.push((w.clone(), ids.of(w.target.pid).1.clone())),
            Err(refusal) => refused = refused.or(Some(refusal)),
        }
    }
    match refused {
        Some(refusal) if out.is_empty() => Err(refusal),
        _ => Ok(out),
    }
}

/// What came of bringing put-away windows onto a display for an agent with
/// no Window Request (`recover_onto`, ADR 0007).
enum Recovery {
    /// One came: the hand-over's reply, and the window.
    Placed(Map<String, Value>, WindowTarget),
    /// Those at these indices need the user's word: a Protected App's while
    /// No restrictions is off, a Kept Window, one the user took back, or
    /// one another session holds. Any earlier try's error.
    NeedsConsent(Vec<usize>, Option<ControlError>),
    /// Every try failed: the last error.
    Failed(Option<ControlError>),
}

/// Bring the first of `candidates`, windows that aren't on the user's
/// screen (minimized, hidden or on another Space), onto display `id` as a
/// Handover the agent needs no Window Request for, in every Autonomy Mode
/// (ADR 0007, #413): the user can't see the window where it is. A Protected
/// App's window, unless No restrictions is on, a Kept Window and one the
/// user took back keep the consent flow.
async fn recover_onto(
    core: &Entity<Core>,
    id: DisplayId,
    initial: Option<(crate::model::DisplayKind, u64)>,
    candidates: &[(windows::Window, Option<String>)],
    cx: &mut AsyncApp,
) -> Result<Recovery, ControlError> {
    let unrestricted = crate::autonomy::unrestricted();
    let mut consent = Vec::new();
    let mut last = None;
    for (i, (w, bundle)) in candidates.iter().enumerate() {
        let target = w.target;
        let (protected, kept, allowed) = core.read_with(cx, |c, _| {
            (
                c.autonomy.protected(bundle.as_deref()),
                c.autonomy.kept.contains(target.window_id),
                c.displays.may_hand_over(id, target, &Authority::Recover),
            )
        });
        if (protected && !unrestricted) || kept {
            consent.push(i);
            continue;
        }
        match allowed {
            Ok(()) => {}
            Err(Refusal::Takeover) => {
                return Err(ControlError::takeover(Refusal::Takeover.message(&w.app)));
            }
            Err(Refusal::Ended) => return Err(ended_during_lifetime(core, id, initial, cx)),
            Err(_) => {
                consent.push(i);
                continue;
            }
        }
        log::info!(
            "display {id}: window {} ({}) is off the user's screen; recovering it",
            target.window_id,
            w.app
        );
        match hand_over(
            core,
            id,
            initial,
            w.clone(),
            Authority::Recover,
            None,
            None,
            cx,
        )
        .await
        {
            Ok(reply) => return Ok(Recovery::Placed(reply, target)),
            // The user can see it now: theirs to give, as any window on
            // their screen.
            Err(e) if e.code == NOW_ON_SCREEN => {
                log::info!(
                    "display {id}: window {} came onto the user's screen before it moved; it needs their word",
                    target.window_id
                );
                consent.push(i);
            }
            Err(e) => {
                log::info!(
                    "display {id}: window {} didn't come onto the display: {e:?}",
                    target.window_id
                );
                last = Some(e);
            }
        }
    }
    Ok(if consent.is_empty() {
        Recovery::Failed(last)
    } else {
        Recovery::NeedsConsent(consent, last)
    })
}

/// A running app's windows, sorted for a reopen (`launch::windowless`),
/// with its windows on screen and every window id now (#413). Only level-0
/// windows count; one on screen counts as open once bigger than a helper.
/// Blocking.
fn probe_windowless(
    pid: i32,
) -> (
    agent_screen_model::launch::Windowless,
    Vec<u32>,
    std::collections::HashSet<u32>,
) {
    use agent_screen_model::launch::AppWindow;
    let open: std::collections::HashSet<u32> = cg::on_screen_ids_where(|p, layer, b| {
        p == pid && layer == 0 && b.width > 40.0 && b.height > 40.0
    })
    .into_iter()
    .collect();
    let shown = cg::on_screen_ids();
    let ax_map: std::collections::HashMap<u32, bool> =
        ax::windows_minimized(pid).into_iter().collect();
    let hidden = app::is_hidden(pid);
    let windows: Vec<AppWindow> = cg::windows_of(pid)
        .into_iter()
        .filter(|w| w.layer == 0)
        .filter(|w| open.contains(&w.target.window_id) || !shown.contains(&w.target.window_id))
        .map(|w| {
            let wid = w.target.window_id;
            let on_screen = open.contains(&wid);
            let ax = ax_map.get(&wid).copied();
            let away = (!on_screen).then(|| {
                let (held, unshown) = cg::spaces(wid);
                let spaces = if held < 0 || unshown < 0 { -1 } else { unshown };
                PutAway::of(ax.is_some(), ax.unwrap_or(false), hidden, spaces)
            });
            AppWindow {
                window: wid,
                on_screen,
                ax,
                away,
                width: w.bounds.width,
                height: w.bounds.height,
            }
        })
        .collect();
    let mut on_screen: Vec<u32> = open.into_iter().collect();
    on_screen.sort_unstable();
    (
        agent_screen_model::launch::windowless(&windows),
        on_screen,
        cg::all_ids(),
    )
}

/// The running app place_window reopens onto the display (#413): the one
/// window `wanted` belongs to, or the app the agent named, when it runs as
/// one process with no window on screen anywhere. Its pid, bundle and
/// name. Blocking.
fn closed_app(
    wanted: Option<i64>,
    named: Option<&(NamedApp, Option<access::AppId>)>,
) -> Option<(i32, std::path::PathBuf, String)> {
    let own = std::process::id() as i32;
    let mut pids: Vec<i32> = match (wanted, named) {
        (Some(window), _) => cg::all_windows()
            .into_iter()
            .filter(|w| w.target.window_id as i64 == window)
            .map(|w| w.target.pid)
            .collect(),
        (None, Some((named, found))) => {
            let by_bundle: Vec<i32> = found
                .iter()
                .flat_map(|f| app::pids_of_bundle_id(&f.bundle_id))
                .collect();
            if by_bundle.is_empty() {
                cg::all_windows()
                    .into_iter()
                    .filter(|w| named.is_owner(&w.owner_name))
                    .map(|w| w.target.pid)
                    .collect()
            } else {
                by_bundle
            }
        }
        (None, None) => Vec::new(),
    };
    pids.sort_unstable();
    pids.dedup();
    pids.retain(|&p| p != own);
    let [pid] = pids[..] else {
        return None;
    };
    let open = cg::on_screen_ids_where(|p, layer, b| {
        p == pid && layer == 0 && b.width > 40.0 && b.height > 40.0
    });
    if !open.is_empty() {
        return None;
    }
    let bundle = app::bundle_of(pid)?;
    let name = app::name(pid).unwrap_or_else(|| bundle.display().to_string());
    Some((pid, bundle, name))
}

/// Reopen a running app whose window is closed onto display `id`, as
/// launch_app does for it, and give the window the frame the agent asked
/// for (#413): place_window never sends the agent to ask the user for a
/// Dock click. For a `wanted` window id, only that window answers, and the
/// app is never asked for a new window in its place.
#[allow(clippy::too_many_arguments)]
async fn reopen_for_place(
    core: &Entity<Core>,
    id: DisplayId,
    initial: Option<(crate::model::DisplayKind, u64)>,
    pid: i32,
    bundle: std::path::PathBuf,
    name: String,
    wanted: Option<i64>,
    asked: FrameRequest,
    earlier: Option<ControlError>,
    cx: &mut AsyncApp,
) -> Reply {
    log::info!("display {id}: {name} has no window on screen; reopening it onto the display");
    let reopen_only = wanted.and_then(|w| u32::try_from(w).ok());
    let launched = launch(
        core,
        id,
        &bundle.to_string_lossy(),
        None,
        &Start {
            reopen_only,
            reopen_pid: Some(pid),
            ..Start::default()
        },
        cx,
    )
    .await?;
    let window = match launched.window {
        Some(window) if reopen_only.is_none_or(|w| w == window.target.window_id) => window,
        Some(other) => {
            return Err(ControlError::failed(format!(
                "{name} showed window {} instead of window {}: that window stays where it is",
                other.target.window_id,
                wanted.unwrap_or_default()
            )));
        }
        None => {
            if let Some(err) = earlier {
                return Err(err);
            }
            return Err(ControlError::failed(match launched.reason {
                Some("reopen_needs_consent") => format!(
                    "{name} is running with no window open, and its window is a Protected App's or one the user keeps or took back, so Agent Screen didn't reopen it. Ask the user to open it, then call place_window again: it then asks them for it"
                ),
                Some("reopen_failed") if reopen_only.is_some() => format!(
                    "{name} is running and window {} isn't open: reopening the app didn't show that window. Call place_window with app {name} for the window it shows now",
                    wanted.unwrap_or_default()
                ),
                why => format!(
                    "{name} is running with no window on screen, and reopening it showed none ({}): it answered neither the reopen event, open -g, nor its Window menu",
                    why.unwrap_or("no window came")
                ),
            }));
        }
    };
    let alive = core.read_with(cx, |c, _| {
        initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt))
    });
    if !alive {
        return Err(ended_during_lifetime(core, id, initial, cx));
    }
    let mut reply = frame_window(core, id, initial, window.target, asked, cx).await?;
    reply.insert("windowId".into(), json!(window.target.window_id));
    reply.insert("reopened".into(), json!(true));
    Ok(reply)
}

/// Why the off-screen windows `away` returned aren't on screen: the most
/// telling reason among them.
fn why_off_screen(away: &[(windows::Window, PutAway)]) -> Option<PutAway> {
    away.iter()
        .map(|(_, why)| *why)
        .min_by_key(|why| why.rank())
}

/// place_window's `not_found` for a window id that is no stray and no
/// window of the user's on screen: where the window is. It names the app
/// only for a window on the user's screen. Blocking.
fn no_such_window(id: i64, holders: &Holders) -> String {
    let on_screen = windows::all()
        .into_iter()
        .find(|w| w.target.window_id as i64 == id);
    let mut label = None;
    let sighting = match on_screen {
        Some(w) if w.layer != 0 && windows::display_role(&w).accepts_window_request() => {
            WindowSighting::NotDocument { app: w.app }
        }
        Some(w) if !windows::display_role(&w).accepts_window_request() => {
            let (holder, name) = holders.at_named(w.target.window_id, &w.bounds);
            label = name;
            WindowSighting::OnAgentDisplay(holder)
        }
        // It left the list between the two reads.
        Some(_) => WindowSighting::OffScreen(PutAway::Unknown),
        None => match cg::on_screen_windows()
            .into_iter()
            .find(|w| w.target.window_id as i64 == id)
        {
            // On screen, but a window place_window never offers: a menu,
            // a floating window above the panel levels, a small one, or
            // Agent Screen's own.
            Some(w) => {
                let window = windows::Window {
                    target: w.target,
                    app: w.owner_name,
                    title: w.title,
                    bounds: w.bounds,
                    layer: w.layer,
                    off_display: false,
                };
                if windows::display_role(&window).accepts_window_request() {
                    WindowSighting::NotDocument { app: window.app }
                } else {
                    let (holder, name) = holders.at_named(window.target.window_id, &window.bounds);
                    label = name;
                    WindowSighting::OnAgentDisplay(holder)
                }
            }
            None if u32::try_from(id).is_ok_and(|i| cg::all_ids().contains(&i)) => {
                let away = windows::put_away(|w| w.target.window_id as i64 == id);
                WindowSighting::OffScreen(why_off_screen(&away).unwrap_or(PutAway::Unknown))
            }
            None => WindowSighting::Gone,
        },
    };
    placement::no_window_named(id, &sighting, label.as_deref())
}

/// place_window's `not_found` for an app no stray and no window of the
/// user's on screen matched: why its windows on screen weren't offered,
/// or what was searched. Blocking.
fn no_app_window(
    display: DisplayId,
    text: &str,
    named: &NamedApp,
    found: Option<access::AppId>,
    holders: &Holders,
) -> String {
    let mut ids = AppIds::default();
    let mine: Vec<windows::Window> = windows::all()
        .into_iter()
        .filter(|w| is_named(w, None, Some(named), &mut ids))
        .collect();
    let online = windows::online_display_areas();
    // A document window that matched yet wasn't offered is on an Agent
    // Display.
    let documents: Vec<&windows::Window> = mine
        .iter()
        .filter(|w| w.layer == 0 && !windows::display_role(w).accepts_window_request())
        .collect();
    let mut holder_labels: Option<(String, usize)> = None;
    let sighting = if let Some(here) = documents.iter().find(|w| {
        agent_screen_model::arrangement::effective_agent_display(
            &w.bounds,
            &online,
            windows::recorded_owner(w.target.window_id),
        )
        .is_some_and(|(owner, _)| owner == display)
    }) {
        AppSighting::OnThisDisplay {
            window_id: here.target.window_id,
        }
    } else if let Some(w) = mine
        .iter()
        .find(|w| windows::display_role(w).accepts_window_request())
    {
        AppSighting::OnlyPanels {
            name: w.app.clone(),
        }
    } else if !mine.is_empty() {
        let resolved: Vec<(Holder, Option<String>)> = mine
            .iter()
            .map(|w| holders.at_named(w.target.window_id, &w.bounds))
            .collect();
        holder_labels =
            placement::join_holder_labels(resolved.iter().filter_map(|(_, l)| l.as_deref()));
        AppSighting::OnAgentDisplay(Holder::of_all(resolved.into_iter().map(|(h, _)| h)))
    } else {
        // A window anywhere, hidden or on another Space, names its app by
        // its owner name, which the app's own name may not be.
        let running = found
            .as_ref()
            .filter(|f| app::is_running(&f.bundle_id))
            .map(|f| f.name.clone())
            .or_else(|| {
                cg::all_windows()
                    .into_iter()
                    .find(|w| named.is_owner(&w.owner_name))
                    .map(|w| w.owner_name)
            });
        // Its windows that exist off screen say why none is on it (#221).
        let away = running.as_ref().map(|_| {
            let mut ids = AppIds::default();
            windows::put_away(|w| w.layer == 0 && is_named(w, None, Some(named), &mut ids))
        });
        match (running, found) {
            (Some(name), _) => match away.as_deref().and_then(why_off_screen) {
                Some(why) => AppSighting::PutAway { name, why },
                None => AppSighting::NoWindow { name },
            },
            (None, Some(found)) => AppSighting::NotRunning { name: found.name },
            (None, None) => AppSighting::Unknown,
        }
    };
    placement::no_app_window_named(
        text,
        &sighting,
        holder_labels.as_ref().map(|(s, n)| (s.as_str(), *n)),
    )
}

/// Ask the user for one of their windows with a Window Request, and wait
/// for the answer. Granted, the window goes over as a Handover. `held`:
/// another Agent Session or a Review Display holds it, the card names the
/// holder, and Hand Over moves it from there as a Placement (ADR 0017).
/// What the Autonomy Mode made of a place_window for the user's windows.
enum ByMode {
    /// It took this one, as a Handover.
    Took(Map<String, Value>, WindowTarget),
    /// The user answers on a card, for candidate `index`, and why the
    /// mode left it to them.
    Ask {
        index: usize,
        why: Option<crate::autonomy::CardNote>,
        held: Option<Held>,
        seq: Option<u64>,
    },
}

/// Each candidate as the mode's matrix sees it: a Kept Window, a Protected
/// App's, In Use, a button held on it.
async fn subjects(
    core: &Entity<Core>,
    candidates: &[(windows::Window, Option<String>)],
    cx: &mut AsyncApp,
) -> Vec<autonomy::Subject> {
    let ids: Vec<u32> = candidates.iter().map(|(w, _)| w.target.window_id).collect();
    let used: Vec<(bool, bool)> = off(cx, move || {
        ids.into_iter()
            .map(|w| {
                (
                    crate::mac::activity::in_use(w),
                    crate::mac::activity::pressed_on(w),
                )
            })
            .collect()
    })
    .await;
    let marks: Vec<(bool, bool, Option<bool>)> = core.read_with(cx, |c, _| {
        candidates
            .iter()
            .map(|(w, bundle)| {
                (
                    c.autonomy.kept.contains(w.target.window_id),
                    c.autonomy.protected(bundle.as_deref()),
                    transit_in_use(c, w.target.window_id),
                )
            })
            .collect()
    });
    marks
        .into_iter()
        .zip(used)
        .map(
            |((kept, protected, transit), (in_use, pressed))| autonomy::Subject {
                protected,
                kept,
                in_use: transit.unwrap_or(in_use),
                pressed,
            },
        )
        .collect()
}

/// For a window on the Transit Display, whether it is In Use: only for a
/// while after the user's input there in the Viewer, since nothing else
/// reaches it (ADR 0031). None for any other window.
fn transit_in_use(c: &Core, window: u32) -> Option<bool> {
    let transit = &c.displays.transit;
    transit
        .holds(window)
        .then(|| transit.in_use(window, c.elapsed_ms()))
}

fn same_lifetime_in(
    c: &Core,
    id: DisplayId,
    initial: Option<(crate::model::DisplayKind, u64)>,
) -> bool {
    initial.is_some_and(|(_, lt)| c.displays.get(id).is_some_and(|d| d.lifetime == lt))
}

/// The mode decides a Window Request for the user's windows: take the
/// first, front to back, it may take; in Auto, wait for the first In Use
/// to be free; or leave it to the user.
#[allow(clippy::too_many_arguments)]
async fn by_mode(
    core: &Entity<Core>,
    id: DisplayId,
    initial: Option<(crate::model::DisplayKind, u64)>,
    candidates: &[(windows::Window, Option<String>)],
    timeout: Option<f64>,
    intent: window_turn::Intent,
    cx: &mut AsyncApp,
) -> Result<ByMode, ControlError> {
    let mut hands = off(cx, crate::mac::activity::hands).await;
    let subjects = subjects(core, candidates, cx).await;
    let mode = crate::autonomy::mode();
    hands.unrestricted = crate::autonomy::unrestricted();
    // A window another Agent Session holds is not the user's: it moves by
    // Window Turn, or on the card for a Protected App, never by the mode
    // (ADR 0030).
    let held: Vec<bool> = core.read_with(cx, |c, _| {
        if !initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt)) {
            return Err(ended_during_lifetime_in(c, id, initial));
        }
        Ok(candidates
            .iter()
            .map(|(w, _)| c.displays.owned_elsewhere(id, w.target))
            .collect())
    })?;
    let decisions: Vec<autonomy::Decision> = subjects
        .iter()
        .zip(&held)
        .map(|(s, &held)| match held {
            true => autonomy::Decision::AskPath,
            false => autonomy::decide(mode, autonomy::Crossing::UserWindow, *s, &hands),
        })
        .collect();
    if let Some(i) = decisions.iter().position(|d| *d == autonomy::Decision::Go) {
        let window = candidates[i].0.clone();
        let target = window.target;
        return take_by_mode(core, id, initial, window, mode, None, cx)
            .await
            .map(|reply| ByMode::Took(reply, target));
    }
    if let Some(i) = decisions
        .iter()
        .position(|d| *d == autonomy::Decision::WaitWindow)
    {
        return wait_for_window(core, id, initial, candidates, i, None, timeout, intent, cx).await;
    }
    Ok(ByMode::Ask {
        index: 0,
        why: card_note(
            mode,
            autonomy::Crossing::UserWindow,
            subjects[0],
            &hands,
            &candidates[0].0.app,
        ),
        held: None,
        seq: None,
    })
}

fn card_note(
    mode: autonomy::Mode,
    crossing: autonomy::Crossing,
    subject: autonomy::Subject,
    hands: &agent_screen_model::user_activity::Hands,
    app: &str,
) -> Option<crate::autonomy::CardNote> {
    crate::autonomy::CardNote::from_ask_reason(
        autonomy::ask_reason(mode, crossing, subject, hands),
        app,
    )
}

/// Error code returned by `hand_over` when another session or Review Display
/// took the window before handover confirmation (#414).
const HELD_ELSEWHERE: &str = "held_elsewhere";

/// hand_over's internal code when a recovery's window came onto the user's
/// screen before it moved (`windows::NOW_ON_SCREEN`): `recover_onto` sends
/// it through the consent flow, and never returns this code to an agent.
const NOW_ON_SCREEN: &str = "now_on_screen";

/// The mode takes the window, as a Handover that returns to the user.
#[allow(clippy::too_many_arguments)]
async fn take_by_mode(
    core: &Entity<Core>,
    id: DisplayId,
    initial: Option<(crate::model::DisplayKind, u64)>,
    window: windows::Window,
    mode: autonomy::Mode,
    request_seq: Option<u64>,
    cx: &mut AsyncApp,
) -> Result<Map<String, Value>, ControlError> {
    let target = window.target;
    let app = window.app.clone();
    let unused = crate::mac::activity::unused_ms(target.window_id)
        .map(|ms| format!("unused {} s", ms / 1000))
        .unwrap_or_else(|| "unused".into());
    let reply = hand_over(
        core,
        id,
        initial,
        window,
        Authority::Mode(mode),
        None,
        request_seq,
        cx,
    )
    .await?;
    let line = format!(
        "autonomy: took {app} window {} for display {id} ({}, {unused})",
        target.window_id,
        mode.as_str()
    );
    log::info!("{line}");
    crate::lifecycle::line(&line);
    crate::mac::recording::note(
        id,
        json!({ "action": "placeWindow", "by": "mode", "autonomyMode": mode.as_str(), "windowId": target.window_id }),
    );
    Ok(reply)
}

/// Resolve a `where_now` snapshot into a `ByMode` result naming the current
/// holder (or user window) so Auto In Use Hand Over fallbacks never show a
/// stale holder, and honor YOLO/mode directly when the current state is
/// already covered without opening a card (#414).
#[allow(clippy::too_many_arguments)]
async fn ask_from_now(
    now: Now,
    window: &windows::Window,
    id: DisplayId,
    initial: Option<(crate::model::DisplayKind, u64)>,
    index: usize,
    seq: u64,
    core: &Entity<Core>,
    cx: &mut AsyncApp,
) -> Result<ByMode, ControlError> {
    let target = window.target;
    let app = &window.app;
    match now {
        Now::Here => Ok(ByMode::Took(Map::new(), target)),
        Now::Held(current) => {
            if current.place == held::Place::Review {
                let (mode, subject, hands) = window_autonomy_state(core, target, false, cx).await;
                if autonomy::decide(mode, autonomy::Crossing::ReviewWindow, subject, &hands)
                    == autonomy::Decision::Go
                {
                    let mut reply = transfer_window_inner(
                        core,
                        current.display,
                        &current.label,
                        id,
                        initial,
                        target,
                        app,
                        window_turn::Why::User,
                        None,
                        true,
                        Some(seq),
                        cx,
                    )
                    .await?;
                    let line = format!(
                        "autonomy: took {app} window {} from {} for display {id} ({}, review)",
                        target.window_id,
                        current.label,
                        mode.as_str()
                    );
                    log::info!("{line}");
                    crate::lifecycle::line(&line);
                    crate::mac::recording::note(
                        id,
                        json!({ "action": "placeWindow", "by": "mode", "autonomyMode": mode.as_str(), "windowId": target.window_id }),
                    );
                    reply.insert("by".into(), json!("mode"));
                    reply.insert("authority".into(), json!("mode"));
                    reply.insert("autonomyMode".into(), json!(mode.as_str()));
                    return Ok(ByMode::Took(reply, target));
                }
                return Ok(ByMode::Ask {
                    index,
                    why: card_note(mode, autonomy::Crossing::ReviewWindow, subject, &hands, app),
                    held: Some(current),
                    seq: Some(seq),
                });
            }
            let (_, subject, hands) = window_autonomy_state(core, target, false, cx).await;
            let why = (subject.protected && !hands.unrestricted)
                .then(|| crate::autonomy::CardNote::Protected(app.to_string()));
            Ok(ByMode::Ask {
                index,
                why,
                held: Some(current),
                seq: Some(seq),
            })
        }
        Now::Users(_) => {
            let (mode, subject, hands) = window_autonomy_state(core, target, true, cx).await;
            if autonomy::decide(mode, autonomy::Crossing::UserWindow, subject, &hands)
                == autonomy::Decision::Go
            {
                let reply =
                    take_by_mode(core, id, initial, window.clone(), mode, Some(seq), cx).await?;
                return Ok(ByMode::Took(reply, target));
            }
            Ok(ByMode::Ask {
                index,
                why: card_note(mode, autonomy::Crossing::UserWindow, subject, &hands, app),
                held: None,
                seq: Some(seq),
            })
        }
        Now::Unheld => Err(ControlError::failed(format!(
            "the {app} window moved to another display while waiting, so nothing moved. Call list_windows on your displays, then place_window again"
        ))),
        Now::Gone => Err(ControlError::failed(format!(
            "the {app} window closed while waiting"
        ))),
    }
}

/// In Auto, the window the agent asked for is In Use: the request waits
/// as a line on the display's tile, with no card, and the window moves the
/// moment it is no longer In Use. Hand Over and Keep on the line answer
/// it; a change to Ask shows the card; the call's timeout ends it with
/// `window_in_use`.
#[allow(clippy::too_many_arguments)]
async fn wait_for_window(
    core: &Entity<Core>,
    id: DisplayId,
    initial: Option<(crate::model::DisplayKind, u64)>,
    candidates: &[(windows::Window, Option<String>)],
    index: usize,
    expected_seq: Option<u64>,
    timeout: Option<f64>,
    intent: window_turn::Intent,
    cx: &mut AsyncApp,
) -> Result<ByMode, ControlError> {
    let (window, _) = candidates[index].clone();
    let target = window.target;
    let app = window.app.clone();
    let named = NamedWindow {
        target,
        app: window.app.clone(),
        title: window.title.clone(),
    };
    let initial = initial
        .or_else(|| core.read_with(cx, |c, _| c.displays.get(id).map(|d| (d.kind, d.lifetime))));
    let (seq, serial, mut answer) = core.update(cx, |c, cx| {
        if !initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt)) {
            return Err(ended_during_lifetime_in(c, id, initial));
        }
        c.wait_for_window(id, named, expected_seq, cx)
            .ok_or_else(|| {
                ControlError::failed(format!(
                    "your request for the {app} window was withdrawn: you asked for another window"
                ))
            })
    })?;
    log::info!(
        "display {id}: window {} ({app}) is in use; waiting in auto",
        target.window_id
    );
    let seconds = timeout.unwrap_or(120.0).clamp(1.0, 600.0);
    let until = Instant::now() + Duration::from_secs_f64(seconds);
    let _waiting = crate::mac::activity::Waiting::start();
    let same_live = |cx: &AsyncApp| {
        core.read_with(cx, |c, _| {
            initial.is_some_and(|(_, lifetime)| c.displays.is_same_live_display(id, lifetime))
        })
    };
    let mut buffered_answer = None;
    let outcome = loop {
        if !same_live(cx) {
            break Err(ended_during_lifetime(core, id, initial, cx));
        }
        let received = buffered_answer.take().unwrap_or_else(|| answer.try_recv());
        match received {
            Ok(Some(crate::autonomy::WaitAnswer::HandOver)) => {
                if !core.read_with(cx, |c, _| c.is_current_window_request(id, seq)) {
                    break Err(ControlError::failed(format!(
                        "your request for the {app} window was withdrawn: you asked for another window"
                    )));
                }
                let physical_on = off(cx, move || windows::physical_display_of(target)).await;
                if !core.read_with(cx, |c, _| c.is_current_window_request(id, seq)) {
                    break Err(ControlError::failed(format!(
                        "your request for the {app} window was withdrawn: you asked for another window"
                    )));
                }
                let held_now =
                    core.read_with(cx, |c, _| c.displays.held_by(id, target, physical_on));
                let remaining = until
                    .saturating_duration_since(Instant::now())
                    .as_secs_f64();
                if let Some(other) = held_now {
                    break match other.place {
                        // The Auto In Use waiting line never named a Review
                        // Display holder: route through `ask_from_now` so YOLO
                        // moves an eligible Review window directly while Ask /
                        // Auto shows a named-holder Window Request card
                        // (ADR 0017, #414).
                        held::Place::Review => {
                            ask_from_now(
                                Now::Held(other),
                                &window,
                                id,
                                initial,
                                index,
                                seq,
                                core,
                                cx,
                            )
                            .await
                        }
                        held::Place::Display | held::Place::UserScreen => {
                            let (_, subject, hands) =
                                window_autonomy_state(core, target, false, cx).await;
                            if subject.protected && !hands.unrestricted {
                                // Protected App held by another live session
                                // requires a named-holder card (ADR 0030).
                                Ok(ByMode::Ask {
                                    index,
                                    why: Some(crate::autonomy::CardNote::Protected(app.clone())),
                                    held: Some(other),
                                    seq: Some(seq),
                                })
                            } else {
                                match super::turn::take_turn(
                                    core,
                                    id,
                                    initial,
                                    window.clone(),
                                    other.clone(),
                                    Some(seq),
                                    Some(remaining),
                                    intent,
                                    cx,
                                )
                                .await
                                {
                                    Ok(reply) => Ok(ByMode::Took(reply, target)),
                                    Err(e)
                                        if e.code == super::turn::PROTECTED
                                            || e.code == super::turn::HOLDER_ENDED =>
                                    {
                                        let now = where_now(core, id, target, cx).await;
                                        ask_from_now(
                                            now, &window, id, initial, index, seq, core, cx,
                                        )
                                        .await
                                    }
                                    Err(e) => Err(e),
                                }
                            }
                        }
                    };
                }
                break match hand_over(
                    core,
                    id,
                    initial,
                    window.clone(),
                    Authority::User,
                    None,
                    Some(seq),
                    cx,
                )
                .await
                {
                    Ok(reply) => Ok(ByMode::Took(reply, target)),
                    Err(e) if e.code == HELD_ELSEWHERE => {
                        // Another session or Review Display took the window
                        // during Hand Over: resolve its current holder and open
                        // the named-holder card per ADR 0017 / ADR 0030 (#414).
                        match where_now(core, id, target, cx).await {
                            Now::Held(current) if current.place != held::Place::Review => {
                                let (_, subject, hands) =
                                    window_autonomy_state(core, target, false, cx).await;
                                if subject.protected && !hands.unrestricted {
                                    Ok(ByMode::Ask {
                                        index,
                                        why: Some(crate::autonomy::CardNote::Protected(
                                            app.clone(),
                                        )),
                                        held: Some(current),
                                        seq: Some(seq),
                                    })
                                } else {
                                    match super::turn::take_turn(
                                        core,
                                        id,
                                        initial,
                                        window.clone(),
                                        current,
                                        Some(seq),
                                        Some(remaining),
                                        intent,
                                        cx,
                                    )
                                    .await
                                    {
                                        Ok(reply) => Ok(ByMode::Took(reply, target)),
                                        Err(err)
                                            if err.code == super::turn::PROTECTED
                                                || err.code == super::turn::HOLDER_ENDED =>
                                        {
                                            let now = where_now(core, id, target, cx).await;
                                            ask_from_now(
                                                now, &window, id, initial, index, seq, core, cx,
                                            )
                                            .await
                                        }
                                        Err(err) => Err(err),
                                    }
                                }
                            }
                            now => {
                                ask_from_now(now, &window, id, initial, index, seq, core, cx).await
                            }
                        }
                    }
                    Err(e) => Err(e),
                };
            }
            Ok(Some(crate::autonomy::WaitAnswer::Keep)) => {
                if !core.read_with(cx, |c, _| c.is_current_window_request(id, seq)) {
                    break Err(ControlError::failed(format!(
                        "your request for the {app} window was withdrawn: you asked for another window"
                    )));
                }
                core.update(cx, |c, _| c.autonomy.keep(target.window_id));
                break Err(ControlError::failed(format!(
                    "the user declined to hand over the {app} window; it stays theirs. Work without it, or launch the app yourself with launch_app"
                )));
            }
            Ok(None) => {}
            // Replaced by a newer wait on the display.
            Err(_) => {
                break Err(ControlError::failed(format!(
                    "your request for the {app} window was withdrawn: you asked for another window"
                )));
            }
        }
        let mut hands = off(cx, crate::mac::activity::hands).await;
        let subject = subjects(core, std::slice::from_ref(&candidates[index]), cx)
            .await
            .remove(0);
        let mode = crate::autonomy::mode();
        hands.unrestricted = crate::autonomy::unrestricted();
        if !same_live(cx) {
            break Err(ended_during_lifetime(core, id, initial, cx));
        }
        if !core.read_with(cx, |c, _| c.is_current_window_request(id, seq)) {
            break Err(ControlError::failed(format!(
                "your request for the {app} window was withdrawn: you asked for another window"
            )));
        }
        // Re-check for Keep / HandOver / replacement that landed during the
        // off-thread activity reads before letting Auto move the window (#414).
        match answer.try_recv() {
            Ok(None) => {}
            ready => {
                buffered_answer = Some(ready);
                continue;
            }
        }
        match autonomy::decide(mode, autonomy::Crossing::UserWindow, subject, &hands) {
            autonomy::Decision::Go => {
                // Remove the wait synchronously on the main thread before moving.
                // Returns `true` only if `(id, serial)` was still present and
                // unanswered; otherwise a Keep/HandOver answer or replacement
                // already landed and must be handled instead (#414).
                let unclaimed =
                    core.update(cx, |c, cx| c.take_unanswered_window_wait(id, serial, cx));
                if !unclaimed {
                    match answer.try_recv() {
                        Ok(None) => {
                            break Err(ControlError::failed(format!(
                                "your request for the {app} window was withdrawn: you asked for another window"
                            )));
                        }
                        ready => {
                            buffered_answer = Some(ready);
                            continue;
                        }
                    }
                }
                break take_by_mode(core, id, initial, window.clone(), mode, Some(seq), cx)
                    .await
                    .map(|reply| ByMode::Took(reply, target));
            }
            // Back in Ask, or the window became kept or protected: the
            // card shows.
            autonomy::Decision::AskPath => {
                break Ok(ByMode::Ask {
                    index,
                    why: card_note(mode, autonomy::Crossing::UserWindow, subject, &hands, &app),
                    held: None,
                    seq: Some(seq),
                });
            }
            _ => {}
        }
        if Instant::now() >= until {
            if !same_live(cx) {
                break Err(ended_during_lifetime(core, id, initial, cx));
            }
            let ago = crate::mac::activity::unused_ms(target.window_id)
                .map(|ms| format!(" (last used {} s ago)", ms / 1000))
                .unwrap_or_default();
            break Err(ControlError::with_code(
                "window_in_use",
                format!(
                    "the user is using this {app} window{ago}. In Auto it moves once they have not used it for 120 s. Work on something else and call place_window again, or ask the user in chat and pass their words as user_instruction"
                ),
            ));
        }
        cx.background_executor()
            .timer(Duration::from_millis(
                agent_screen_model::user_activity::WAITING_SAMPLE_MS,
            ))
            .await;
    };
    core.update(cx, |c, cx| c.end_window_wait(id, serial, cx));
    outcome
}

#[allow(clippy::too_many_arguments)]
async fn request_window(
    core: &Entity<Core>,
    id: DisplayId,
    initial: Option<(crate::model::DisplayKind, u64)>,
    window: windows::Window,
    held: Option<Held>,
    initial_note: Option<crate::autonomy::CardNote>,
    existing_seq: Option<u64>,
    timeout: Option<f64>,
    intent: window_turn::Intent,
    cx: &mut AsyncApp,
) -> Result<Map<String, Value>, ControlError> {
    request_window_with(
        core,
        id,
        initial,
        window,
        held,
        initial_note,
        existing_seq,
        timeout,
        intent,
        None,
        cx,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn request_window_with(
    core: &Entity<Core>,
    id: DisplayId,
    initial: Option<(crate::model::DisplayKind, u64)>,
    window: windows::Window,
    held: Option<Held>,
    initial_note: Option<crate::autonomy::CardNote>,
    existing_seq: Option<u64>,
    timeout: Option<f64>,
    intent: window_turn::Intent,
    initial_asked: Option<Asked>,
    cx: &mut AsyncApp,
) -> Result<Map<String, Value>, ControlError> {
    let app = window.app.clone();
    let mut held = held;
    let total_seconds = timeout.unwrap_or(120.0).clamp(1.0, 600.0);
    let deadline = Instant::now() + Duration::from_secs_f64(total_seconds);
    let mut moved_holders = 0usize;
    let seq = core.update(cx, |c, cx| {
        if !initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt)) {
            return Err(ended_during_lifetime_in(c, id, initial));
        }
        let seq = match existing_seq {
            Some(seq) if !c.is_current_window_request(id, seq) => {
                return Err(ControlError::failed(format!(
                    "your request for the {app} window was withdrawn: you asked for another window"
                )));
            }
            Some(seq) => seq,
            None => c.begin_window_request(id),
        };
        match initial_note {
            Some(note) => c.window_notes.insert(id, note),
            None => c.window_notes.remove(&id),
        };
        cx.notify();
        Ok(seq)
    })?;
    let outcome = request_window_loop(
        core,
        id,
        initial,
        window,
        &mut held,
        seq,
        total_seconds,
        deadline,
        &mut moved_holders,
        intent,
        initial_asked,
        cx,
    )
    .await;
    core.update(cx, |c, _| {
        if same_lifetime_in(c, id, initial) && c.is_current_window_request(id, seq) {
            c.window_notes.remove(&id);
        }
    });
    outcome
}

#[allow(clippy::too_many_arguments)]
async fn request_window_loop(
    core: &Entity<Core>,
    id: DisplayId,
    initial: Option<(crate::model::DisplayKind, u64)>,
    window: windows::Window,
    held: &mut Option<Held>,
    seq: u64,
    total_seconds: f64,
    deadline: Instant,
    moved_holders: &mut usize,
    intent: window_turn::Intent,
    initial_asked: Option<Asked>,
    cx: &mut AsyncApp,
) -> Result<Map<String, Value>, ControlError> {
    let app = window.app.clone();
    // The user consents to the holder the card names. When the window has
    // moved to another holder by the time they answer, a new card names
    // that one (ADR 0017). If the user switches Ask -> Auto while the window
    // is In Use, hand off to `wait_for_window` and return here if Auto stops.
    let mut pending_asked: Option<Asked> = initial_asked;
    loop {
        let asked = match pending_asked.take() {
            Some(a) => a,
            None => {
                let rem = deadline
                    .saturating_duration_since(Instant::now())
                    .as_secs_f64();
                let step_timeout = Some(rem.max(1.0));
                ask_window(
                    core,
                    id,
                    initial,
                    window.clone(),
                    held.clone(),
                    seq,
                    step_timeout,
                    cx,
                )
                .await?
            }
        };
        match asked {
            Asked::Done(reply) => return Ok(reply),
            Asked::Again(now) => {
                *moved_holders += 1;
                if *moved_holders >= 3 {
                    return Err(ControlError::failed(format!(
                        "the {app} window kept moving between agent sessions while the user decided, so nothing moved. Call place_window again"
                    )));
                }
                log::info!(
                    "display {id}: window {} ({app}) is with {} now; asking the user again",
                    window.target.window_id,
                    now.label
                );
                *held = Some(now);
            }
            Asked::WaitInAuto { remaining } => {
                let target = window.target;
                let bundle = off(cx, move || app::bundle_id(target.pid)).await;
                let candidate = [(window.clone(), bundle)];
                match wait_for_window(
                    core,
                    id,
                    initial,
                    &candidate,
                    0,
                    Some(seq),
                    Some(remaining),
                    intent.clone(),
                    cx,
                )
                .await?
                {
                    ByMode::Took(reply, _) => return Ok(reply),
                    ByMode::Ask {
                        why,
                        held: next_held,
                        ..
                    } => {
                        *held = next_held;
                        if Instant::now() >= deadline {
                            let review_held = held
                                .as_ref()
                                .is_some_and(|h| h.place == held::Place::Review);
                            let crossing = if review_held {
                                autonomy::Crossing::ReviewWindow
                            } else {
                                autonomy::Crossing::UserWindow
                            };
                            let (mode, subject, hands) =
                                window_autonomy_state(core, target, held.is_none(), cx).await;
                            let reason = if held.is_some()
                                && !review_held
                                && subject.protected
                                && !hands.unrestricted
                            {
                                Some(autonomy::AskReason::ProtectedApp)
                            } else {
                                autonomy::ask_reason(mode, crossing, subject, &hands)
                            };
                            return Err(ControlError::failed(held::timed_out_message_with(
                                &app,
                                total_seconds,
                                held.as_ref(),
                                mode,
                                reason,
                            )));
                        }
                        core.update(cx, |c, cx| {
                            if initial
                                .is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt))
                                && c.is_current_window_request(id, seq)
                            {
                                match why {
                                    Some(note) => c.window_notes.insert(id, note),
                                    None => c.window_notes.remove(&id),
                                };
                                cx.notify();
                            }
                        });
                    }
                }
            }
            Asked::Reask {
                held: next_held,
                why,
            } => {
                *held = next_held;
                if !core.read_with(cx, |c, _| c.is_current_window_request(id, seq)) {
                    return Err(ControlError::failed(format!(
                        "your request for the {app} window was withdrawn: you asked for another window"
                    )));
                }
                if Instant::now() >= deadline {
                    let review_held = held
                        .as_ref()
                        .is_some_and(|h| h.place == held::Place::Review);
                    let crossing = if review_held {
                        autonomy::Crossing::ReviewWindow
                    } else {
                        autonomy::Crossing::UserWindow
                    };
                    let (mode, subject, hands) =
                        window_autonomy_state(core, window.target, held.is_none(), cx).await;
                    let reason = if held.is_some()
                        && !review_held
                        && subject.protected
                        && !hands.unrestricted
                    {
                        Some(autonomy::AskReason::ProtectedApp)
                    } else {
                        autonomy::ask_reason(mode, crossing, subject, &hands)
                    };
                    return Err(ControlError::failed(held::timed_out_message_with(
                        &app,
                        total_seconds,
                        held.as_ref(),
                        mode,
                        reason,
                    )));
                }
                core.update(cx, |c, cx| {
                    if initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt))
                        && c.is_current_window_request(id, seq)
                    {
                        match why {
                            Some(note) => c.window_notes.insert(id, note),
                            None => c.window_notes.remove(&id),
                        };
                        cx.notify();
                    }
                });
            }
            Asked::TakeTurn { remaining } => {
                let target = window.target;
                if !core.read_with(cx, |c, _| c.is_current_window_request(id, seq)) {
                    return Err(ControlError::failed(format!(
                        "your request for the {app} window was withdrawn: you asked for another window"
                    )));
                }
                match where_now(core, id, target, cx).await {
                    Now::Here => return Ok(Map::new()),
                    Now::Held(now) if now.place != held::Place::Review => {
                        let (_, subject, hands) =
                            window_autonomy_state(core, target, false, cx).await;
                        if subject.protected && !hands.unrestricted {
                            pending_asked = Some(Asked::Reask {
                                held: Some(now),
                                why: Some(crate::autonomy::CardNote::Protected(app.clone())),
                            });
                            continue;
                        }
                        match super::turn::take_turn(
                            core,
                            id,
                            initial,
                            window.clone(),
                            now.clone(),
                            Some(seq),
                            Some(remaining),
                            intent.clone(),
                            cx,
                        )
                        .await
                        {
                            Ok(mut reply) => {
                                reply.insert("by".into(), json!("turn"));
                                reply.insert("windowId".into(), json!(target.window_id));
                                return Ok(reply);
                            }
                            Err(e) if e.code == super::turn::PROTECTED => {
                                // `No restrictions` turned back off while
                                // waiting in the Window Turn queue: put the
                                // Protected App card back up (#414).
                                match where_now(core, id, target, cx).await {
                                    Now::Here => return Ok(Map::new()),
                                    Now::Held(h) => {
                                        pending_asked = Some(Asked::Reask {
                                            held: Some(h),
                                            why: Some(crate::autonomy::CardNote::Protected(
                                                app.clone(),
                                            )),
                                        });
                                    }
                                    Now::Users(_) => {
                                        pending_asked = Some(Asked::Reask {
                                            held: None,
                                            why: Some(crate::autonomy::CardNote::Protected(
                                                app.clone(),
                                            )),
                                        });
                                    }
                                    Now::Unheld => {
                                        return Err(ControlError::failed(format!(
                                            "the {app} window moved to another display while waiting, so nothing moved. Call list_windows on your displays, then place_window again"
                                        )));
                                    }
                                    Now::Gone => {
                                        return Err(ControlError::failed(format!(
                                            "the {app} window closed while waiting"
                                        )));
                                    }
                                }
                            }
                            Err(e) if e.code == super::turn::HOLDER_ENDED => {
                                // The holder ended or lost the window before
                                // waiter registration: re-resolve via `where_now`
                                // so an ended source goes through Review rules
                                // instead of Window Turn (#414).
                                *moved_holders += 1;
                                if *moved_holders > 3 {
                                    return Err(ControlError::failed(format!(
                                        "the {app} window moved between displays while waiting; call place_window again"
                                    )));
                                }
                                let rem = deadline
                                    .saturating_duration_since(Instant::now())
                                    .as_secs_f64()
                                    .max(1.0);
                                pending_asked = Some(Asked::TakeTurn { remaining: rem });
                            }
                            Err(e) => return Err(e),
                        }
                    }
                    Now::Held(now) => {
                        *held = Some(now);
                        pending_asked = Some(
                            after_mode_grant(core, id, initial, target, &app, seq, deadline, cx)
                                .await?,
                        );
                    }
                    Now::Users(_) => {
                        *held = None;
                        pending_asked = Some(
                            after_mode_grant(core, id, initial, target, &app, seq, deadline, cx)
                                .await?,
                        );
                    }
                    Now::Unheld => {
                        return Err(ControlError::failed(format!(
                            "the {app} window moved to another display while the user decided, so nothing moved. Call list_windows on your displays, then place_window again"
                        )));
                    }
                    Now::Gone => {
                        return Err(ControlError::failed(format!(
                            "the {app} window closed while the user decided"
                        )));
                    }
                }
            }
        }
    }
}

/// How one Window Request ended for the asker.
enum Asked {
    Done(Map<String, Value>),
    /// The user said Hand Over, but another holder has the window now: ask
    /// again, naming it.
    Again(Held),
    /// User switched Ask -> Auto while the requested User Window is In Use:
    /// hand off to `wait_for_window` with the remaining timeout (#414).
    WaitInAuto {
        remaining: f64,
    },
    /// Autonomy Mode reverted (e.g. rapid Ask -> YOLO -> Ask) after the card
    /// withdrew for mode execution: put the card back up cleanly instead of
    /// dropping the request (#414).
    Reask {
        held: Option<Held>,
        why: Option<crate::autonomy::CardNote>,
    },
    /// Turning on `No restrictions` lifted Protected App gating on a live
    /// holder's window: hand off to Window Turn (`take_turn`) (#414).
    TakeTurn {
        remaining: f64,
    },
}

/// Where a window place_window asked for is when the user answers.
enum Now {
    Gone,
    /// On the asking display already.
    Here,
    Held(Held),
    /// On the user's screen, and no other session holds it.
    Users(windows::Window),
    /// On one of the asker's own other displays, or a display no session
    /// uses.
    Unheld,
}

/// Where window `target` is now, as the session of display `id` sees it.
async fn where_now(
    core: &Entity<Core>,
    id: DisplayId,
    target: WindowTarget,
    cx: &mut AsyncApp,
) -> Now {
    // A window on the Transit Display is the user's, as one stuck on a
    // spare is (ADR 0031), as `place_window_action` reads it.
    // So is one on an Agent Display no session holds (ADR 0017).
    let (known, spares): (Vec<DisplayId>, Vec<DisplayId>) = core.read_with(cx, |c, _| {
        let transit = c.displays.transit.display;
        let unheld = c.displays.unheld_ids();
        (
            c.displays
                .virtual_displays()
                .map(|d| d.id)
                .filter(|&d| Some(d) != transit && !unheld.contains(&d))
                .collect(),
            c.spare_ids()
                .into_iter()
                .chain(transit)
                .chain(unheld.iter().copied())
                .collect(),
        )
    });
    let window = target.window_id;
    let (on, found) = off(cx, move || {
        for o in known {
            if let Some(w) = windows::on_display(o)
                .into_iter()
                .find(|w| w.target.window_id == window)
            {
                return (Some(o), Some(w));
            }
        }
        let w = windows::all()
            .into_iter()
            .find(|w| w.target.window_id == window)
            .filter(|w| {
                windows::display_role(w).accepts_window_request()
                    || windows::on_any(&w.bounds, &spares)
            })
            .or_else(|| {
                // Include put-away windows that candidate discovery
                // (`put_away_candidates`) can bring out unseen so Hand Over
                // and mode wakeups bring them out instead of calling them
                // closed (#414, #413).
                windows::put_away(|w| {
                    w.target.window_id == window
                        && w.layer == 0
                        && (windows::display_role(w).accepts_window_request()
                            || windows::on_any(&w.bounds, &spares))
                })
                .into_iter()
                .find(|(_, why)| why.recoverable())
                .map(|(w, _)| w)
            });
        (None, w)
    })
    .await;
    match (on, found) {
        (Some(o), _) if o == id => Now::Here,
        (Some(o), Some(_)) => core
            .read_with(cx, |c, _| {
                c.displays.held_by_at(id, target, Some(o), c.elapsed_ms())
            })
            .map_or(Now::Unheld, Now::Held),
        (None, Some(w)) => core
            .read_with(cx, |c, _| {
                c.displays.held_by_at(id, target, None, c.elapsed_ms())
            })
            .map_or(Now::Users(w), Now::Held),
        _ => Now::Gone,
    }
}

/// After the user's Hand Over: move the window from where it is now. The
/// holder the card named still has it: a Placement from there. The holder
/// let it go, as when its display ended and sent a Handover home: it is the
/// user's again, and goes over as their Handover, keeping its return
/// location. Another holder has it: ask again.
#[allow(clippy::too_many_arguments)]
async fn after_hand_over(
    core: &Entity<Core>,
    id: DisplayId,
    initial: Option<(crate::model::DisplayKind, u64)>,
    target: WindowTarget,
    app: &str,
    named: Option<&Held>,
    seq: u64,
    cx: &mut AsyncApp,
) -> Result<Asked, ControlError> {
    let same_live = |cx: &AsyncApp| {
        core.read_with(cx, |c, _| {
            initial.is_some_and(|(_, lifetime)| c.displays.is_same_live_display(id, lifetime))
        })
    };
    let still_current =
        |cx: &AsyncApp| core.read_with(cx, |c, _| c.is_current_window_request(id, seq));
    let replaced_err = || {
        ControlError::failed(format!(
            "your request for the {app} window was withdrawn: you asked for another window"
        ))
    };
    if !still_current(cx) {
        return Err(replaced_err());
    }
    let state = match where_now(core, id, target, cx).await {
        Now::Here => held::NowState::Here,
        Now::Held(now) => held::NowState::Held(now),
        Now::Users(window) => held::NowState::Users(window),
        Now::Unheld => held::NowState::Unheld,
        Now::Gone => held::NowState::Gone,
    };
    if !same_live(cx) {
        return Err(ended_during_lifetime(core, id, initial, cx));
    }
    if !still_current(cx) {
        return Err(replaced_err());
    }
    let result = match held::decide_after_hand_over(state, named) {
        held::HandOverAction::AlreadyHere => Ok(Asked::Done(Map::new())),
        held::HandOverAction::Transfer(now) => transfer_window_with_seq(
            core,
            now.display,
            &now.label,
            id,
            initial,
            target,
            app,
            window_turn::Why::User,
            None,
            Some(seq),
            cx,
        )
        .await
        .map(Asked::Done),
        held::HandOverAction::AskAgain(now) => Ok(Asked::Again(now)),
        held::HandOverAction::FromUser(window) => hand_over(
            core,
            id,
            initial,
            window,
            Authority::User,
            None,
            Some(seq),
            cx,
        )
        .await
        .map(Asked::Done),
        held::HandOverAction::MovedUnheld => Err(ControlError::failed(format!(
            "the {app} window moved to another display while the user decided, so nothing moved. Call list_windows on your displays, then place_window again"
        ))),
        held::HandOverAction::Closed => Err(ControlError::failed(format!(
            "the {app} window closed while the user decided"
        ))),
    };
    if !same_live(cx) {
        return Err(ended_during_lifetime(core, id, initial, cx));
    }
    result
}

/// Live Autonomy Mode, target subject, and user hands for a window (#414).
async fn window_autonomy_state(
    core: &Entity<Core>,
    target: WindowTarget,
    check_user_activity: bool,
    cx: &mut AsyncApp,
) -> (
    autonomy::Mode,
    autonomy::Subject,
    agent_screen_model::user_activity::Hands,
) {
    let (bundle, mut hands, in_use, pressed) = off(cx, move || {
        let bundle = app::bundle_id(target.pid);
        let hands = crate::mac::activity::hands();
        let (in_use, pressed) = if check_user_activity {
            (
                crate::mac::activity::in_use(target.window_id),
                crate::mac::activity::pressed_on(target.window_id),
            )
        } else {
            (false, false)
        };
        (bundle, hands, in_use, pressed)
    })
    .await;
    // Sample mode and `unrestricted` AFTER awaiting off-thread reads so rapid
    // mode toggles (e.g. Ask -> YOLO -> Ask) never act on a stale mode (#414).
    let mode = crate::autonomy::mode();
    hands.unrestricted = crate::autonomy::unrestricted();
    let subject = core.read_with(cx, |c, _| autonomy::Subject {
        protected: c.autonomy.protected(bundle.as_deref()),
        kept: c.autonomy.kept.contains(target.window_id),
        in_use: if check_user_activity {
            transit_in_use(c, target.window_id).unwrap_or(in_use)
        } else {
            false
        },
        pressed,
    });
    (mode, subject, hands)
}

/// After an Autonomy Mode change (or turning on `unrestricted`) withdrew an
/// open Window Request card: resolve the window from its current location
/// without bypassing another live session's Window Turn (#414).
#[allow(clippy::too_many_arguments)]
async fn after_mode_grant(
    core: &Entity<Core>,
    id: DisplayId,
    initial: Option<(crate::model::DisplayKind, u64)>,
    target: WindowTarget,
    app: &str,
    seq: u64,
    until: Instant,
    cx: &mut AsyncApp,
) -> Result<Asked, ControlError> {
    let same_live = |cx: &AsyncApp| {
        core.read_with(cx, |c, _| {
            initial.is_some_and(|(_, lifetime)| c.displays.is_same_live_display(id, lifetime))
        })
    };
    let still_current =
        |cx: &AsyncApp| core.read_with(cx, |c, _| c.is_current_window_request(id, seq));
    let replaced_err = || {
        ControlError::failed(format!(
            "your request for the {app} window was withdrawn: you asked for another window"
        ))
    };
    if !same_live(cx) {
        return Err(ended_during_lifetime(core, id, initial, cx));
    }
    if !still_current(cx) {
        return Err(replaced_err());
    }
    let now = where_now(core, id, target, cx).await;
    if !same_live(cx) {
        return Err(ended_during_lifetime(core, id, initial, cx));
    }
    if !still_current(cx) {
        return Err(replaced_err());
    }
    let result = match now {
        Now::Here => Ok(Asked::Done(Map::new())),
        Now::Users(window) => {
            let (live_mode, subject, hands) = window_autonomy_state(core, target, true, cx).await;
            if !still_current(cx) {
                return Err(replaced_err());
            }
            match autonomy::decide(live_mode, autonomy::Crossing::UserWindow, subject, &hands) {
                autonomy::Decision::Go => {
                    match take_by_mode(core, id, initial, window, live_mode, Some(seq), cx).await {
                        Ok(reply) => Ok(Asked::Done(reply)),
                        Err(err) => {
                            if !same_live(cx) {
                                return Err(ended_during_lifetime(core, id, initial, cx));
                            }
                            if !still_current(cx) {
                                return Err(replaced_err());
                            }
                            let (after_mode, after_subject, after_hands) =
                                window_autonomy_state(core, target, true, cx).await;
                            let after_decision = autonomy::decide(
                                after_mode,
                                autonomy::Crossing::UserWindow,
                                after_subject,
                                &after_hands,
                            );
                            if after_decision == autonomy::Decision::Go {
                                return Err(err);
                            }
                            match where_now(core, id, target, cx).await {
                                Now::Here => Ok(Asked::Done(Map::new())),
                                Now::Users(_) => match after_decision {
                                    autonomy::Decision::WaitWindow => Ok(Asked::WaitInAuto {
                                        remaining: until
                                            .saturating_duration_since(Instant::now())
                                            .as_secs_f64()
                                            .max(1.0),
                                    }),
                                    _ => Ok(Asked::Reask {
                                        held: None,
                                        why: card_note(
                                            after_mode,
                                            autonomy::Crossing::UserWindow,
                                            after_subject,
                                            &after_hands,
                                            app,
                                        ),
                                    }),
                                },
                                Now::Held(h) if h.place == held::Place::Review => {
                                    Ok(Asked::Reask {
                                        held: Some(h),
                                        why: card_note(
                                            after_mode,
                                            autonomy::Crossing::ReviewWindow,
                                            after_subject,
                                            &after_hands,
                                            app,
                                        ),
                                    })
                                }
                                Now::Held(_) => Ok(Asked::TakeTurn {
                                    remaining: until
                                        .saturating_duration_since(Instant::now())
                                        .as_secs_f64()
                                        .max(1.0),
                                }),
                                Now::Unheld | Now::Gone => Err(err),
                            }
                        }
                    }
                }
                autonomy::Decision::WaitWindow => Ok(Asked::WaitInAuto {
                    remaining: until
                        .saturating_duration_since(Instant::now())
                        .as_secs_f64()
                        .max(1.0),
                }),
                autonomy::Decision::AskPath | autonomy::Decision::WaitHands(_) => {
                    Ok(Asked::Reask {
                        held: None,
                        why: card_note(
                            live_mode,
                            autonomy::Crossing::UserWindow,
                            subject,
                            &hands,
                            app,
                        ),
                    })
                }
            }
        }
        Now::Held(holder) if holder.place == held::Place::Review => {
            let (live_mode, subject, hands) = window_autonomy_state(core, target, false, cx).await;
            if !still_current(cx) {
                return Err(replaced_err());
            }
            if autonomy::decide(live_mode, autonomy::Crossing::ReviewWindow, subject, &hands)
                != autonomy::Decision::Go
            {
                return Ok(Asked::Reask {
                    held: Some(holder),
                    why: card_note(
                        live_mode,
                        autonomy::Crossing::ReviewWindow,
                        subject,
                        &hands,
                        app,
                    ),
                });
            }
            match transfer_window_inner(
                core,
                holder.display,
                &holder.label,
                id,
                initial,
                target,
                app,
                window_turn::Why::User,
                None,
                true,
                Some(seq),
                cx,
            )
            .await
            {
                Ok(mut reply) => {
                    let line = format!(
                        "autonomy: took {app} window {} from {} for display {id} ({}, review)",
                        target.window_id,
                        holder.label,
                        live_mode.as_str()
                    );
                    log::info!("{line}");
                    crate::lifecycle::line(&line);
                    crate::mac::recording::note(
                        id,
                        json!({ "action": "placeWindow", "by": "mode", "autonomyMode": live_mode.as_str(), "windowId": target.window_id }),
                    );
                    reply.insert("by".into(), json!("mode"));
                    reply.insert("authority".into(), json!("mode"));
                    reply.insert("autonomyMode".into(), json!(live_mode.as_str()));
                    Ok(Asked::Done(reply))
                }
                Err(err) => {
                    if !same_live(cx) {
                        return Err(ended_during_lifetime(core, id, initial, cx));
                    }
                    if !still_current(cx) {
                        return Err(replaced_err());
                    }
                    let (after_mode, after_subject, after_hands) =
                        window_autonomy_state(core, target, false, cx).await;
                    if autonomy::decide(
                        after_mode,
                        autonomy::Crossing::ReviewWindow,
                        after_subject,
                        &after_hands,
                    ) == autonomy::Decision::Go
                    {
                        return Err(err);
                    }
                    match where_now(core, id, target, cx).await {
                        Now::Here => Ok(Asked::Done(Map::new())),
                        Now::Held(h) if h.place == held::Place::Review => Ok(Asked::Reask {
                            held: Some(h),
                            why: card_note(
                                after_mode,
                                autonomy::Crossing::ReviewWindow,
                                after_subject,
                                &after_hands,
                                app,
                            ),
                        }),
                        Now::Held(_) => Ok(Asked::TakeTurn {
                            remaining: until
                                .saturating_duration_since(Instant::now())
                                .as_secs_f64()
                                .max(1.0),
                        }),
                        Now::Users(_) => {
                            let (u_mode, u_subject, u_hands) =
                                window_autonomy_state(core, target, true, cx).await;
                            match autonomy::decide(
                                u_mode,
                                autonomy::Crossing::UserWindow,
                                u_subject,
                                &u_hands,
                            ) {
                                autonomy::Decision::WaitWindow => Ok(Asked::WaitInAuto {
                                    remaining: until
                                        .saturating_duration_since(Instant::now())
                                        .as_secs_f64()
                                        .max(1.0),
                                }),
                                _ => Ok(Asked::Reask {
                                    held: None,
                                    why: card_note(
                                        u_mode,
                                        autonomy::Crossing::UserWindow,
                                        u_subject,
                                        &u_hands,
                                        app,
                                    ),
                                }),
                            }
                        }
                        Now::Unheld | Now::Gone => Err(err),
                    }
                }
            }
        }
        Now::Held(_) => Ok(Asked::TakeTurn {
            remaining: until
                .saturating_duration_since(Instant::now())
                .as_secs_f64()
                .max(1.0),
        }),
        Now::Unheld => Err(ControlError::failed(format!(
            "the {app} window moved to another display while the user decided, so nothing moved. Call list_windows on your displays, then place_window again"
        ))),
        Now::Gone => Err(ControlError::failed(format!(
            "the {app} window closed while the user decided"
        ))),
    };
    if !same_live(cx) {
        return Err(ended_during_lifetime(core, id, initial, cx));
    }
    result
}

/// One Window Request, and what came of the user's answer.
#[allow(clippy::too_many_arguments)]
async fn ask_window(
    core: &Entity<Core>,
    id: DisplayId,
    initial: Option<(crate::model::DisplayKind, u64)>,
    window: windows::Window,
    held: Option<Held>,
    seq: u64,
    timeout: Option<f64>,
    cx: &mut AsyncApp,
) -> Result<Asked, ControlError> {
    let target = window.target;
    let app = window.app.clone();
    let named = NamedWindow {
        target,
        app: window.app,
        title: window.title,
    };
    let initial = initial
        .or_else(|| core.read_with(cx, |c, _| c.displays.get(id).map(|d| (d.kind, d.lifetime))));
    let seconds = timeout.unwrap_or(120.0).clamp(1.0, 600.0);
    let until = Instant::now() + Duration::from_secs_f64(seconds);
    let review_held = held
        .as_ref()
        .is_some_and(|h| h.place == held::Place::Review);
    let live_held = held.is_some() && !review_held;
    let crossing = if review_held {
        autonomy::Crossing::ReviewWindow
    } else {
        autonomy::Crossing::UserWindow
    };
    let check_activity = held.is_none();
    let (init_bundle, init_hands, init_in_use, init_pressed) = off(cx, move || {
        let bundle = app::bundle_id(target.pid);
        let hands = crate::mac::activity::hands();
        let (in_use, pressed) = if check_activity {
            (
                crate::mac::activity::in_use(target.window_id),
                crate::mac::activity::pressed_on(target.window_id),
            )
        } else {
            (false, false)
        };
        (bundle, hands, in_use, pressed)
    })
    .await;
    enum Open {
        TakeTurn,
        Go,
        WaitInAuto,
        Card(
            agent_screen_model::request::RequestId,
            futures::channel::oneshot::Receiver<Resolution>,
            futures::channel::oneshot::Receiver<()>,
            bool,
        ),
    }
    let opened = core.update(cx, |c, cx| {
        if !initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt)) {
            return Err(ended_during_lifetime_in(c, id, initial));
        }
        if !c.is_current_window_request(id, seq) {
            return Err(ControlError::failed(format!(
                "your request for the {app} window was withdrawn: you asked for another window"
            )));
        }
        let mut watch_unlock = false;
        if live_held {
            if !c.autonomy.protected(init_bundle.as_deref()) {
                // `No restrictions` turned back on before the card opened: go
                // straight to Window Turn instead of leaving an unnecessary card
                // open (#414).
                c.window_notes.remove(&id);
                cx.notify();
                return Ok(Open::TakeTurn);
            }
            // Refresh the asking reason when a card names a protected live
            // holder (e.g. after `Asked::Again` switches holders) (#414).
            c.window_notes
                .insert(id, crate::autonomy::CardNote::Protected(app.clone()));
        } else {
            let live_mode = crate::autonomy::mode();
            let mut live_hands = init_hands;
            live_hands.unrestricted = crate::autonomy::unrestricted();
            let subject = autonomy::Subject {
                protected: c.autonomy.protected(init_bundle.as_deref()),
                kept: c.autonomy.kept.contains(target.window_id),
                in_use: if check_activity {
                    transit_in_use(c, target.window_id).unwrap_or(init_in_use)
                } else {
                    false
                },
                pressed: init_pressed,
            };
            match autonomy::decide(live_mode, crossing, subject, &live_hands) {
                autonomy::Decision::Go => {
                    c.window_notes.remove(&id);
                    cx.notify();
                    return Ok(Open::Go);
                }
                autonomy::Decision::WaitWindow if held.is_none() => {
                    c.window_notes.remove(&id);
                    cx.notify();
                    return Ok(Open::WaitInAuto);
                }
                _ => {
                    let note = card_note(live_mode, crossing, subject, &live_hands, &app);
                    watch_unlock = note == Some(crate::autonomy::CardNote::ScreenLocked);
                    match note {
                        Some(n) => c.window_notes.insert(id, n),
                        None => c.window_notes.remove(&id),
                    };
                }
            }
        }
        let watch = c.watch_autonomy();
        let (request, answer) = c
            .displays
            .request_window(id, named, held.clone())
            .ok_or_else(|| ended_during_lifetime_in(c, id, initial))?;
        cx.notify();
        Ok(Open::Card(request, answer, watch, watch_unlock))
    })?;
    let (request, answer, mode_watch, mut watch_unlock) = match opened {
        Open::TakeTurn => {
            return Ok(Asked::TakeTurn {
                remaining: until
                    .saturating_duration_since(Instant::now())
                    .as_secs_f64()
                    .max(1.0),
            });
        }
        Open::Go => {
            return after_mode_grant(core, id, initial, target, &app, seq, until, cx).await;
        }
        Open::WaitInAuto => {
            return Ok(Asked::WaitInAuto {
                remaining: until
                    .saturating_duration_since(Instant::now())
                    .as_secs_f64()
                    .max(1.0),
            });
        }
        Open::Card(request, answer, mode_watch, watch_unlock) => {
            (request, answer, mode_watch, watch_unlock)
        }
    };
    let mut answer = answer.fuse();
    let mut mode_watch = mode_watch.fuse();
    let mut mode_watch_closed = false;
    let resolution = loop {
        enum WaitEvent {
            Answered(Resolution),
            ModeChanged(bool),
            PollUnlock,
            Timeout,
        }
        let now = Instant::now();
        let poll_due = watch_unlock.then(|| {
            now + Duration::from_millis(agent_screen_model::user_activity::WAITING_SAMPLE_MS)
        });
        let is_poll = poll_due.is_some_and(|p| p < until);
        let next_wake = if is_poll {
            poll_due.expect("checked")
        } else {
            until
        };
        let timer = cx
            .background_executor()
            .timer(next_wake.saturating_duration_since(now));
        let event = if mode_watch_closed {
            futures::select_biased! {
                res = answer => WaitEvent::Answered(res.unwrap_or(Resolution::Ended)),
                _ = FutureExt::fuse(timer) => if is_poll { WaitEvent::PollUnlock } else { WaitEvent::Timeout },
            }
        } else {
            futures::select_biased! {
                res = answer => WaitEvent::Answered(res.unwrap_or(Resolution::Ended)),
                woken = mode_watch => WaitEvent::ModeChanged(woken.is_ok()),
                _ = FutureExt::fuse(timer) => if is_poll { WaitEvent::PollUnlock } else { WaitEvent::Timeout },
            }
        };
        match event {
            WaitEvent::Answered(res) => break res,
            WaitEvent::Timeout => {
                let timed_out = core.update(cx, |c, cx| {
                    let timed_out = initial.is_some_and(|(_, lifetime)| {
                        c.displays
                            .time_out_window_in_lifetime(id, lifetime, request)
                    });
                    if timed_out {
                        cx.notify();
                    }
                    timed_out
                });
                // An answer that came with the timer stands.
                if timed_out {
                    break Resolution::TimedOut;
                }
                break answer.await.unwrap_or(Resolution::Ended);
            }
            WaitEvent::ModeChanged(false) => {
                mode_watch_closed = true;
            }
            WaitEvent::ModeChanged(true) | WaitEvent::PollUnlock => {
                if matches!(event, WaitEvent::ModeChanged(true)) {
                    // Re-arm before awaiting off-thread reads so back-to-back
                    // toggles are never missed.
                    mode_watch = core.update(cx, |c, _| c.watch_autonomy()).fuse();
                }
                let check_activity = held.is_none();
                let (bundle, hands, in_use, pressed) = off(cx, move || {
                    let bundle = app::bundle_id(target.pid);
                    let hands = crate::mac::activity::hands();
                    let (in_use, pressed) = if check_activity {
                        (
                            crate::mac::activity::in_use(target.window_id),
                            crate::mac::activity::pressed_on(target.window_id),
                        )
                    } else {
                        (false, false)
                    };
                    (bundle, hands, in_use, pressed)
                })
                .await;
                if live_held {
                    // A Protected App card naming a live holder becomes
                    // eligible for Window Turn as soon as `No restrictions`
                    // turns on (#414).
                    let withdrew = core.update(cx, |c, cx| {
                        if c.autonomy.protected(bundle.as_deref()) {
                            return false;
                        }
                        let ok = initial.is_some_and(|(_, lt)| {
                            c.displays.withdraw_window_in_lifetime(id, lt, request)
                        });
                        if ok {
                            c.window_notes.remove(&id);
                            cx.notify();
                        }
                        ok
                    });
                    if withdrew {
                        let remaining = until
                            .saturating_duration_since(Instant::now())
                            .as_secs_f64()
                            .max(1.0);
                        return Ok(Asked::TakeTurn { remaining });
                    }
                    continue;
                }
                // Re-evaluate mode and `unrestricted` synchronously in the
                // same update that withdraws the card, so rapid toggles
                // (e.g. Ask -> YOLO -> Ask during the background read) never
                // withdraw the card under stale authority (#414).
                enum WakeAction {
                    Go,
                    WaitInAuto,
                    KeepCard(bool),
                }
                let action = core.update(cx, |c, cx| {
                    let live_mode = crate::autonomy::mode();
                    let mut live_hands = hands;
                    live_hands.unrestricted = crate::autonomy::unrestricted();
                    let subject = autonomy::Subject {
                        protected: c.autonomy.protected(bundle.as_deref()),
                        kept: c.autonomy.kept.contains(target.window_id),
                        in_use: if check_activity {
                            transit_in_use(c, target.window_id).unwrap_or(in_use)
                        } else {
                            false
                        },
                        pressed,
                    };
                    let decision = autonomy::decide(live_mode, crossing, subject, &live_hands);
                    if decision == autonomy::Decision::Go {
                        let withdrew = initial.is_some_and(|(_, lt)| {
                            c.displays.withdraw_window_in_lifetime(id, lt, request)
                        });
                        if withdrew {
                            c.window_notes.remove(&id);
                            cx.notify();
                            return WakeAction::Go;
                        }
                        return WakeAction::KeepCard(false);
                    }
                    if decision == autonomy::Decision::WaitWindow && held.is_none() {
                        let withdrew = initial.is_some_and(|(_, lt)| {
                            c.displays.withdraw_window_in_lifetime(id, lt, request)
                        });
                        if withdrew {
                            c.window_notes.remove(&id);
                            cx.notify();
                            return WakeAction::WaitInAuto;
                        }
                        return WakeAction::KeepCard(false);
                    }
                    let note = card_note(live_mode, crossing, subject, &live_hands, &app);
                    let still_locked = note == Some(crate::autonomy::CardNote::ScreenLocked);
                    let still_ours = initial.is_some_and(|(_, lt)| {
                        c.displays.get(id).is_some_and(|d| {
                            d.lifetime == lt
                                && d.requests
                                    .get(agent_screen_model::request::Kind::Window)
                                    .map(|r| r.id)
                                    == Some(request)
                        })
                    });
                    if still_ours {
                        match note {
                            Some(n) => c.window_notes.insert(id, n),
                            None => c.window_notes.remove(&id),
                        };
                        cx.notify();
                    }
                    WakeAction::KeepCard(still_ours && still_locked)
                });
                match action {
                    WakeAction::Go => {
                        return after_mode_grant(core, id, initial, target, &app, seq, until, cx)
                            .await;
                    }
                    WakeAction::WaitInAuto => {
                        let remaining = until
                            .saturating_duration_since(Instant::now())
                            .as_secs_f64()
                            .max(1.0);
                        return Ok(Asked::WaitInAuto { remaining });
                    }
                    WakeAction::KeepCard(still_locked) => {
                        watch_unlock = still_locked;
                    }
                }
            }
        }
    };
    match (resolution, &held) {
        (Resolution::HandedOver(_), Some(held)) => {
            return after_hand_over(core, id, initial, target, &app, Some(held), seq, cx).await;
        }
        // The user's window, which another session took while they decided.
        (Resolution::Claimed, _) => {
            return after_hand_over(core, id, initial, target, &app, None, seq, cx).await;
        }
        (Resolution::HandedOver(_), None) => {}
        (Resolution::Declined, Some(held)) => {
            // A Review Display's window is the user's to keep: no mode
            // takes it on a repeat (ADR 0025). `Core::answer` also records
            // Keep synchronously; guard this fallback with `seq` (#414).
            if held.place == held::Place::Review {
                core.update(cx, |c, _| {
                    if c.is_current_window_request(id, seq) {
                        c.autonomy.keep(target.window_id);
                    }
                });
            }
            return Err(ControlError::failed(held::declined_message(&app, held)));
        }
        (Resolution::Declined, None) => {
            // Keep: no Autonomy Mode takes it again (ADR 0025).
            core.update(cx, |c, _| {
                if c.is_current_window_request(id, seq) {
                    c.autonomy.keep(target.window_id);
                }
            });
            return Err(ControlError::failed(format!(
                "the user declined to hand over the {app} window; it stays theirs. Work without it, or launch the app yourself with launch_app"
            )));
        }
        (Resolution::TimedOut, _) => {
            let (mode, subject, hands) =
                window_autonomy_state(core, target, held.is_none(), cx).await;
            let reason =
                if held.is_some() && !review_held && subject.protected && !hands.unrestricted {
                    Some(autonomy::AskReason::ProtectedApp)
                } else {
                    autonomy::ask_reason(mode, crossing, subject, &hands)
                };
            return Err(ControlError::failed(held::timed_out_message_with(
                &app,
                seconds,
                held.as_ref(),
                mode,
                reason,
            )));
        }
        (Resolution::Replaced, _) => {
            return Err(ControlError::failed(format!(
                "your request for the {app} window was withdrawn: you asked for another window"
            )));
        }
        _ => {
            return Err(ended_during_lifetime(core, id, initial, cx));
        }
    }
    // The Handover moves it off the main thread; wait until it is there.
    let same_live = |cx: &AsyncApp| {
        core.read_with(cx, |c, _| {
            initial.is_some_and(|(_, lifetime)| c.displays.is_same_live_display(id, lifetime))
        })
    };
    for _ in 0..30 {
        if !same_live(cx) {
            return Err(ended_during_lifetime(core, id, initial, cx));
        }
        if core.read_with(cx, |c, _| c.displays.owned_elsewhere(id, target)) {
            return Err(ControlError::failed(format!(
                "another session took the {app} window before the handover completed; call place_window again to request it from that session"
            )));
        }
        let there = off(cx, move || {
            windows::on_display(id).iter().any(|w| w.target == target)
        })
        .await;
        if !same_live(cx) {
            return Err(ended_during_lifetime(core, id, initial, cx));
        }
        if there {
            return Ok(Asked::Done(Map::from_iter([(
                "handedOver".into(),
                Value::Bool(true),
            )])));
        }
        cx.background_executor()
            .timer(Duration::from_millis(100))
            .await;
    }
    if !same_live(cx) {
        return Err(ended_during_lifetime(core, id, initial, cx));
    }
    Err(ControlError::failed(format!(
        "the user handed over the {app} window, but it didn't reach the display"
    )))
}

/// The window place_window names that another Agent Session holds on its
/// display, or that waits on a Review Display, with its holder: the first
/// match, display by display.
async fn held_window(
    core: &Entity<Core>,
    id: DisplayId,
    wanted: Option<i64>,
    matcher: Option<NamedApp>,
    cx: &mut AsyncApp,
) -> Option<(windows::Window, Held)> {
    let holders: Vec<DisplayId> = core.read_with(cx, |c, _| {
        let probe = WindowTarget {
            pid: 0,
            window_id: 0,
        };
        c.displays
            .virtual_displays()
            .filter(|d| c.displays.held_by(id, probe, Some(d.id)).is_some())
            .map(|d| d.id)
            .collect()
    });
    if holders.is_empty() {
        return None;
    }
    let found = off(cx, move || {
        let mut ids = AppIds::default();
        let mut found = Vec::new();
        for o in holders {
            for w in windows::on_display(o) {
                if (wanted.is_some() || w.layer == 0)
                    && is_named(&w, wanted, matcher.as_ref(), &mut ids)
                {
                    found.push((o, w));
                }
            }
        }
        found
    })
    .await;
    core.read_with(cx, |c, _| {
        let now_ms = c.elapsed_ms();
        found.into_iter().find_map(|(on, w)| {
            let held = c.displays.held_by_at(id, w.target, Some(on), now_ms)?;
            Some((w, held))
        })
    })
}

/// place_window for a window another session holds. A live session's
/// moves by Window Turn, with no card, in every Autonomy Mode (ADR 0030),
/// except a Protected App's, which the user gives on the Window Request
/// card. A Review Display's window is the user's to give (ADR 0017): YOLO
/// moves it, and else the card asks. The user's words relayed from the
/// conversation move either at once when they name the window or its app.
#[allow(clippy::too_many_arguments)]
async fn take_held(
    core: &Entity<Core>,
    id: DisplayId,
    initial: Option<(crate::model::DisplayKind, u64)>,
    window: windows::Window,
    held: Held,
    words: Option<String>,
    timeout: Option<f64>,
    intent: window_turn::Intent,
    asked: FrameRequest,
    cx: &mut AsyncApp,
) -> Reply {
    let target = window.target;
    let app = window.app.clone();
    let named = match words.clone() {
        Some(text) => {
            let owner = window.app.clone();
            off(cx, move || {
                let name = app::name(target.pid).unwrap_or_default();
                let bundle = app::bundle_id(target.pid).unwrap_or_default();
                held::names_window(&text, &[&owner, &name, &bundle])
            })
            .await
        }
        None => false,
    };
    let review = held.place == held::Place::Review;
    let (protected, mut hands) = off(cx, move || {
        (app::bundle_id(target.pid), crate::mac::activity::hands())
    })
    .await;
    let mode = crate::autonomy::mode();
    hands.unrestricted = crate::autonomy::unrestricted();
    let subject = core.read_with(cx, |c, _| {
        if !initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt)) {
            return Err(ended_during_lifetime_in(c, id, initial));
        }
        Ok(autonomy::Subject {
            kept: c.autonomy.kept.contains(target.window_id),
            protected: c.autonomy.protected(protected.as_deref()),
            ..autonomy::Subject::default()
        })
    })?;
    let yolo = review
        && autonomy::decide(mode, autonomy::Crossing::ReviewWindow, subject, &hands)
            == autonomy::Decision::Go;
    let mut reply = match words {
        Some(text) if named => {
            core.update(cx, |c, _| {
                if !initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt)) {
                    return Err(ended_during_lifetime_in(c, id, initial));
                }
                if let Some(access) = c.displays.access_mut(id) {
                    access.last = Some(Instruction {
                        action: ChatAction::Place,
                        text: text.clone(),
                    });
                }
                Ok(())
            })?;
            log::info!(
                "display {id}: window {} ({app}) taken from {} on the user's words {text:?}",
                target.window_id,
                held.label
            );
            let mut reply = super::turn::user_move(core, id, initial, &window, &held, cx).await?;
            reply.insert("by".into(), json!("chat"));
            reply
        }
        _ if yolo => {
            let mut reply = transfer_window_inner(
                core,
                held.display,
                &held.label,
                id,
                initial,
                target,
                &app,
                window_turn::Why::User,
                None,
                true,
                None,
                cx,
            )
            .await?;
            let line = format!(
                "autonomy: took {app} window {} from {} for display {id} ({}, review)",
                target.window_id,
                held.label,
                mode.as_str()
            );
            log::info!("{line}");
            crate::lifecycle::line(&line);
            crate::mac::recording::note(
                id,
                json!({ "action": "placeWindow", "by": "mode", "autonomyMode": mode.as_str(), "windowId": target.window_id }),
            );
            reply.insert("by".into(), json!("mode"));
            reply.insert("authority".into(), json!("mode"));
            reply.insert("autonomyMode".into(), json!(mode.as_str()));
            reply
        }
        _ if review || subject.protected => {
            let note = if review {
                card_note(
                    mode,
                    autonomy::Crossing::ReviewWindow,
                    subject,
                    &hands,
                    &app,
                )
            } else {
                Some(crate::autonomy::CardNote::Protected(app.clone()))
            };
            request_window(
                core,
                id,
                initial,
                window,
                Some(held),
                note,
                None,
                timeout,
                intent,
                cx,
            )
            .await?
        }
        _ => {
            let seq = core.update(cx, |c, cx| {
                if !initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt)) {
                    return Err(ended_during_lifetime_in(c, id, initial));
                }
                let seq = c.begin_window_request(id);
                cx.notify();
                Ok(seq)
            })?;
            match super::turn::take_turn(
                core,
                id,
                initial,
                window.clone(),
                held.clone(),
                Some(seq),
                timeout,
                intent.clone(),
                cx,
            )
            .await
            {
                Ok(mut reply) => {
                    reply.insert("by".into(), json!("turn"));
                    reply.insert("windowId".into(), json!(target.window_id));
                    reply
                }
                Err(e) if e.code == super::turn::PROTECTED => {
                    // `No restrictions` turned off while queued in Window
                    // Turn: fall back to the Protected App card only if this
                    // request still owns the display's sequence (#414).
                    let current = match where_now(core, id, target, cx).await {
                        Now::Here => {
                            let mut r = Map::new();
                            r.insert("windowId".into(), json!(target.window_id));
                            return Ok(r);
                        }
                        Now::Held(h) => Some(h),
                        Now::Users(_) => None,
                        Now::Unheld => {
                            return Err(ControlError::failed(format!(
                                "the {app} window moved to another display while waiting, so nothing moved. Call list_windows on your displays, then place_window again"
                            )));
                        }
                        Now::Gone => {
                            return Err(ControlError::failed(format!(
                                "the {app} window closed while waiting"
                            )));
                        }
                    };
                    request_window(
                        core,
                        id,
                        initial,
                        window,
                        current,
                        Some(crate::autonomy::CardNote::Protected(app.clone())),
                        Some(seq),
                        timeout,
                        intent,
                        cx,
                    )
                    .await?
                }
                Err(e) if e.code == super::turn::HOLDER_ENDED => {
                    // The holder ended or lost the window before waiter
                    // registration: re-resolve through `Asked::TakeTurn` so an
                    // ended source goes through the Review Display decision
                    // (card in Ask/Auto, direct in YOLO) (#414).
                    let rem = timeout.unwrap_or(120.0).clamp(1.0, 600.0);
                    request_window_with(
                        core,
                        id,
                        initial,
                        window,
                        None,
                        None,
                        Some(seq),
                        timeout,
                        intent,
                        Some(Asked::TakeTurn { remaining: rem }),
                        cx,
                    )
                    .await?
                }
                Err(e) => return Err(e),
            }
        }
    };
    core.read_with(cx, |c, _| {
        if !initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt)) {
            return Err(ended_during_lifetime_in(c, id, initial));
        }
        Ok(())
    })?;
    reply.extend(frame_window(core, id, initial, target, asked, cx).await?);
    Ok(reply)
}

/// Move a window another session holds from display `from` onto display
/// `to`: on the user's answer or their words, or by Window Turn (ADR 0030).
/// Reconcile a window that settled or rolled back onto an already-ended
/// display: return `true` when Window Turn still owes a move off `holder`,
/// or schedule its one-shot deferred return when no turn remains (#414).
/// `newly_landed` is true only when the window arrived on ended `to` (never yet
/// attempted to return home); rollback onto `from` returns only if `from`'s
/// end-of-display return had actually been deferred by Window Turn.
fn settle_ended_holder(
    c: &mut Core,
    holder: DisplayId,
    window: u32,
    newly_landed: bool,
    cx: &mut gpui::Context<Core>,
) -> bool {
    if !c.displays.get(holder).is_some_and(|d| d.is_ended()) {
        return false;
    }
    if newly_landed {
        c.defer_end_handover(holder, window);
    }
    if c.displays.turn_leaving(holder).contains(&window) {
        return true;
    }
    c.return_deferred_end_handover(holder, window, cx);
    false
}

/// The holder's records let it go; a Handover the user gave the holder
/// still returns to the user (ADR 0017). A window coming back from a visit
/// gets the record its session had. Both sessions hear it once in `turns`.
#[allow(clippy::too_many_arguments)]
pub(super) async fn transfer_window(
    core: &Entity<Core>,
    from: DisplayId,
    label: &str,
    to: DisplayId,
    to_initial: Option<(crate::model::DisplayKind, u64)>,
    target: WindowTarget,
    app: &str,
    why: window_turn::Why,
    due: Option<window_turn::Next>,
    cx: &mut AsyncApp,
) -> Result<Map<String, Value>, ControlError> {
    transfer_window_with_seq(
        core, from, label, to, to_initial, target, app, why, due, None, cx,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn transfer_window_with_seq(
    core: &Entity<Core>,
    from: DisplayId,
    label: &str,
    to: DisplayId,
    to_initial: Option<(crate::model::DisplayKind, u64)>,
    target: WindowTarget,
    app: &str,
    why: window_turn::Why,
    due: Option<window_turn::Next>,
    request_seq: Option<u64>,
    cx: &mut AsyncApp,
) -> Result<Map<String, Value>, ControlError> {
    transfer_window_inner(
        core,
        from,
        label,
        to,
        to_initial,
        target,
        app,
        why,
        due,
        false,
        request_seq,
        cx,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn transfer_window_inner(
    core: &Entity<Core>,
    from: DisplayId,
    label: &str,
    to: DisplayId,
    to_initial: Option<(crate::model::DisplayKind, u64)>,
    target: WindowTarget,
    app: &str,
    why: window_turn::Why,
    due: Option<window_turn::Next>,
    auto_review: bool,
    request_seq: Option<u64>,
    cx: &mut AsyncApp,
) -> Result<Map<String, Value>, ControlError> {
    let w = target.window_id;
    let to_initial = to_initial
        .or_else(|| core.read_with(cx, |c, _| c.displays.get(to).map(|d| (d.kind, d.lifetime))));
    // A move on the user's word waits for the holder's input to end; the
    // mover's waits for nothing, and its pick is checked below.
    if due.is_none() {
        super::turn::inputs_done(core, from, w, cx).await?;
    }
    // A Review Display may have a window still physically parked on it after
    // its return finished and failed/bounced back (#414). Never race an
    // active `return_handovers` / `send_home_from`, and verify pure physical
    // placement (ignoring `RECORDED_OWNERS`) off-thread.
    let (stranded_from_lt, actively_returning) = core.read_with(cx, |c, _| {
        let Some(d) = c
            .displays
            .get(from)
            .filter(|d| d.is_ended() && (d.returned.contains(&w) || !d.holds(target)))
        else {
            return (None, false);
        };
        if c.is_returning_handover(from, d.lifetime, w) {
            (None, true)
        } else {
            (Some(d.lifetime), false)
        }
    });
    if actively_returning {
        return Err(ControlError::failed(format!(
            "the {app} window is currently returning to the user from {label}; call place_window again in a moment"
        )));
    }
    let turn_waiter = matches!(due, Some(window_turn::Next::To(_, _)));
    let (stranded_review, auto_check, turn_bundle) =
        if stranded_from_lt.is_some() || auto_review || turn_waiter {
            let check_stranded = stranded_from_lt.is_some();
            off(cx, move || {
                let stranded = check_stranded && windows::physically_on_display(from, target);
                let bundle = (auto_review || turn_waiter).then(|| app::bundle_id(target.pid));
                let auto =
                    auto_review.then(|| (bundle.clone().flatten(), crate::mac::activity::hands()));
                let turn_b = turn_waiter.then(|| bundle.flatten());
                (stranded, auto, turn_b)
            })
            .await
        } else {
            (false, None, None)
        };
    let move_auth = auto_check
        .as_ref()
        .map(|(b, _)| MoveAuth::Review(b.clone()))
        .or_else(|| {
            turn_bundle
                .as_ref()
                .map(|b| MoveAuth::TurnWaiter(b.clone()))
        });
    let (moved, record, back, wait_token, review_source) = core.update(cx, |c, cx| {
        if !to_initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(to, lt)) {
            return Err(ended_during_lifetime_in(c, to, to_initial));
        }
        if request_seq.is_some_and(|seq| !c.is_current_window_request(to, seq)) {
            return Err(ControlError::failed(format!(
                "your request for the {app} window was withdrawn: you asked for another window"
            )));
        }
        if let Some((ref bundle, ref hands)) = auto_check {
            let live_mode = crate::autonomy::mode();
            let mut live_hands = *hands;
            live_hands.unrestricted = crate::autonomy::unrestricted();
            let subject = autonomy::Subject {
                protected: c.autonomy.protected(bundle.as_deref()),
                kept: c.autonomy.kept.contains(w),
                ..autonomy::Subject::default()
            };
            if autonomy::decide(
                live_mode,
                autonomy::Crossing::ReviewWindow,
                subject,
                &live_hands,
            ) != autonomy::Decision::Go
            {
                return Err(ControlError::failed(format!(
                    "the {app} window wasn't moved: the Autonomy Mode or window protection changed. Call place_window again to ask for it"
                )));
            }
        }
        if let Some(ref bundle) = turn_bundle
            && c.autonomy.protected(bundle.as_deref())
        {
            return Err(ControlError::with_code(
                super::turn::PROTECTED,
                format!("the {app} window belongs to a Protected App"),
            ));
        }
        super::turn::settle(c);
        let now = c.elapsed_ms();
        // In the same step as the move: no input of the holder's runs,
        // and the mover's pick still stands (rules 2, 20).
        if let Err(why_not) = c.displays.turn_still_due(w, from, due, now) {
            return Err(ControlError::with_code(
                super::turn::NOT_DUE,
                format!("the {app} window did not move: {why_not}"),
            ));
        }
        cx.notify();
        let record = c
            .displays
            .get(from)
            .and_then(|d| d.records.get(&w).cloned());
        let back = c
            .displays
            .turns
            .slot(w)
            .and_then(|s| s.away.as_ref())
            .filter(|a| a.from == to)
            .and_then(|a| a.record.clone());
        let wait_token = c.displays.turns.waiter_token(w, to);
        let stranded = stranded_review
            && c.displays.get(from).is_some_and(|d| {
                Some(d.lifetime) == stranded_from_lt && !c.is_returning_handover(from, d.lifetime, w)
            });
        let review_source = if stranded {
            Some((from, true))
        } else if auto_review {
            // Recorded Review windows moving under YOLO must also verify
            // physical presence on `from` inside the move lane so a window
            // that reached the user's screen after selection cannot bypass
            // user-window rules (#414).
            Some((from, false))
        } else {
            None
        };
        // Refused unless `from` holds the window (or it was confirmed
        // physically stranded on an ended Review Display with no active return
        // and no live holder); the turn starts only with the move.
        c.displays
            .turn_transfer_on_review(from, to, target, app, now, stranded)
            .map(|m| (m, record, back, wait_token, review_source))
            .map_err(ControlError::failed)
    })?;
    let handed_over = moved.record.origin == Origin::HandedOver;
    let move_token = moved.move_token;
    let explicit_user_transfer = why == window_turn::Why::User && !auto_review;
    let _explicit_handover_guard = explicit_user_transfer.then(|| begin_reopen_handover(w));
    // Capture the reopen token ONCE before the transfer begins so retries and
    // the post-placement guard stay bound to this exact token and never lose
    // protection if an explicit Hand Over clears `REOPEN` meanwhile (#413).
    let captured_reopen_token = (!explicit_user_transfer)
        .then(|| reopened_token(target))
        .flatten();
    let transfer_reopen = match captured_reopen_token {
        Some(token) => ReopenCheck::TokenFrom {
            token,
            from,
            allow_from_source: true,
        },
        None => ReopenCheck::None,
    };
    if let Err(e) = place_and_hold_for_lifetime_with(
        core,
        target,
        to,
        to_initial,
        move_auth.clone(),
        review_source,
        request_seq,
        Some(moved.to_serial()),
        Some(moved.serial()),
        transfer_reopen,
        cx,
    )
    .await
    {
        let same_lt_now = core.read_with(cx, |c, _| same_lifetime_in(c, to, to_initial));
        let physically_on_to =
            same_lt_now && off(cx, move || windows::physically_on_display(to, target)).await;
        if !physically_on_to {
            let still_on_from = !same_lt_now && held(target, from, cx).await;
            let (ended_err, became_protected, kick_turn) = core.update(cx, |c, cx| {
                let same_lt = same_lifetime_in(c, to, to_initial);
                let same_live =
                    to_initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(to, lt));
                let same_move =
                    move_token.is_none_or(|tok| c.displays.turns.is_moving_token(w, tok));
                let from_same_lt = c
                    .displays
                    .get(from)
                    .is_some_and(|d| d.lifetime == moved.from_lifetime);
                let restored_from = same_move && (same_lt || still_on_from);
                if restored_from {
                    c.displays.undo_transfer(moved);
                } else if same_lt {
                    c.displays.finish_transfer(&moved);
                }
                if let Some(tok) = move_token {
                    c.displays.turns.stop_moving(w, tok);
                }
                if same_move && !from_same_lt {
                    c.displays.turns.forget(w);
                } else if same_move && same_lt {
                    let now = c.elapsed_ms();
                    if let Some(wtok) = wait_token {
                        let _ = c.displays.turns.leave_call_token(w, to, wtok, now);
                    }
                }
                let kick_turn = if restored_from && from_same_lt {
                    settle_ended_holder(c, from, w, false, cx)
                } else {
                    false
                };
                cx.notify();
                let became_protected = matches!(
                    move_auth,
                    Some(MoveAuth::TurnWaiter(ref b)) if c.autonomy.protected(b.as_deref())
                );
                (
                    (!same_live).then(|| ended_during_lifetime_in(c, to, to_initial)),
                    became_protected,
                    kick_turn,
                )
            });
            if kick_turn {
                super::turn::kick(core, cx);
            }
            if let Some(err) = ended_err {
                return Err(err);
            }
            if became_protected {
                return Err(ControlError::with_code(
                    super::turn::PROTECTED,
                    format!("the {app} window belongs to a Protected App"),
                ));
            }
            return Err(ControlError::failed(format!(
                "the {app} window could not move from {label}: {e}"
            )));
        }
        // Window physically landed on `to` (e.g. `AXPosition` moved it before
        // `AXSize` was cancelled or settling exited): fall through to the
        // standard commit block so ownership and Window Turn visit return
        // state (`turn_moved_if`) both match physical placement (ADR 0030, #414).
    }
    let from_lifetime = moved.from_lifetime;
    let (ended_err, kick_turn, release_from) = core.update(cx, |c, cx| {
        let same_lt = same_lifetime_in(c, to, to_initial);
        let same_live = to_initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(to, lt));
        let same_move = move_token.is_none_or(|tok| c.displays.turns.is_moving_token(w, tok));
        if same_lt {
            // Always clear the pending transfer marker on the same display
            // lifetime (even if it entered Review Display) so later transfers
            // are never blocked by a stuck `handing_over` entry.
            c.displays.finish_transfer(&moved);
        }
        if !same_live {
            let from_same_lt = c
                .displays
                .get(from)
                .is_some_and(|d| d.lifetime == from_lifetime);
            let mut kick_turn = false;
            let mut committed = false;
            if same_move && same_lt {
                // The window physically landed on `to` before `to` ended during
                // settling: commit `turn_moved_if` onto `to` so its return
                // obligation (`away`) is preserved and the mover immediately
                // sends the visit back to `from` (ADR 0030, #414). If it was a
                // permanent Handover (`Stay`) skipped by `Core::end`'s initial
                // `return_handovers`, return it home now.
                if let Some(record) = back
                    && let Some(d) = c.displays.get_mut(to)
                {
                    d.records.insert(w, record);
                }
                let now = c.elapsed_ms();
                let _ = c.displays.turn_moved_if(
                    w,
                    to,
                    why,
                    record,
                    now,
                    move_token,
                    Some(from_lifetime),
                );
                committed = true;
                kick_turn = settle_ended_holder(c, to, w, true, cx);
            } else {
                if let Some(tok) = move_token {
                    c.displays.turns.stop_moving(w, tok);
                }
                if same_move && !from_same_lt {
                    c.displays.turns.forget(w);
                } else if same_move && from_same_lt {
                    c.displays.undo_transfer(moved);
                    kick_turn = settle_ended_holder(c, from, w, false, cx);
                }
            }
            cx.notify();
            return (
                Some(ended_during_lifetime_in(c, to, to_initial)),
                kick_turn,
                committed && from_same_lt,
            );
        }
        if !same_move {
            cx.notify();
            return (
                Some(ControlError::failed(format!(
                    "the {app} window was taken back or moved by a newer turn before the transfer completed"
                ))),
                false,
                false,
            );
        }
        if let Some(record) = back
            && let Some(d) = c.displays.get_mut(to)
        {
            d.records.insert(w, record);
        }
        let now = c.elapsed_ms();
        let _ = c.displays.turn_moved_if(
            w,
            to,
            why,
            record,
            now,
            move_token,
            Some(from_lifetime),
        );
        cx.notify();
        (None, false, false)
    });
    if release_from {
        release_hold_on(from, w);
        core.update(cx, |c, cx| {
            if c.displays
                .get(from)
                .is_some_and(|d| d.lifetime == from_lifetime)
            {
                let _ = c.input_queue.window_given(from, w);
                cx.notify();
            }
        });
    }
    if kick_turn {
        super::turn::kick(core, cx);
    }
    if let Some(err) = ended_err {
        return Err(err);
    }
    // The window is the asker's now: the original holder's drag in it, held or
    // queued, stops, as it would act on the window on the asker's display.
    let from_same_lt = core.read_with(cx, |c, _| {
        c.displays
            .get(from)
            .is_some_and(|d| d.lifetime == from_lifetime)
    });
    if from_same_lt {
        release_hold_on(from, w);
        let stopped = core.update(cx, |c, cx| {
            let stopped = if c
                .displays
                .get(from)
                .is_some_and(|d| d.lifetime == from_lifetime)
            {
                c.input_queue.window_given(from, w)
            } else {
                0
            };
            cx.notify();
            stopped
        });
        if stopped > 0 {
            log::info!(
                "display {from}: {stopped} input request(s) on window {w} stopped, the window went to another session"
            );
        }
    }
    log::info!(
        "window {w} ({app}) moved from display {from} ({label}) to display {to}, another session's ({})",
        why.as_str()
    );
    let guard_reopen_token = if explicit_user_transfer {
        forget_reopened(w);
        None
    } else {
        captured_reopen_token
    };
    guard_placed_with(
        core,
        target,
        to,
        move_auth.map(MoveAuth::for_retry),
        request_seq,
        guard_reopen_token,
        cx,
    );
    let mut reply = Map::from_iter([("takenFrom".into(), json!(label))]);
    if handed_over {
        reply.insert("handedOver".into(), Value::Bool(true));
    }
    Ok(reply)
}

/// Hand one of the user's windows over on their word or under the
/// session's Window Access: claimed with the check in one step, checked
/// again right before it moves, and given up if a revoke, a Takeover, a
/// Take Back or the display ending came in between.
#[allow(clippy::too_many_arguments)]
async fn hand_over(
    core: &Entity<Core>,
    id: DisplayId,
    initial: Option<(crate::model::DisplayKind, u64)>,
    window: windows::Window,
    authority: Authority,
    words: Option<String>,
    request_seq: Option<u64>,
    cx: &mut AsyncApp,
) -> Result<Map<String, Value>, ControlError> {
    let initial = initial
        .or_else(|| core.read_with(cx, |c, _| c.displays.get(id).map(|d| (d.kind, d.lifetime))));
    let target = window.target;
    let app_name = window.app.clone();
    let title = window.title.clone();
    // A window off screen, minimized, comes home where it would have
    // shown, and back into the Dock (#221).
    let bounds = window.bounds;
    let by = authority.name(words.is_some());
    let (home, mut physical_on) = off(cx, move || {
        let home = crate::dismissal::home_of(target, None)
            .or_else(|| crate::dismissal::home_of(target, Some(bounds)));
        let physical_on = windows::physical_display_of(target);
        (home, physical_on)
    })
    .await;
    // The mode decided before that read: decide again, with no await
    // between this and the move, in case the user pressed Stop or started
    // using the window meanwhile.
    let mut mode_check: Option<(Option<String>, bool)> = None;
    if let Authority::Mode(_) = authority {
        let w = target.window_id;
        let (bundle, in_use, pressed, mut hands, now_physical_on) = off(cx, move || {
            (
                app::bundle_id(target.pid),
                crate::mac::activity::in_use(w),
                crate::mac::activity::pressed_on(w),
                crate::mac::activity::hands(),
                windows::physical_display_of(target),
            )
        })
        .await;
        physical_on = now_physical_on;
        hands.unrestricted = crate::autonomy::unrestricted();
        let (kept, protected, transit) = core.read_with(cx, |c, _| {
            (
                c.autonomy.kept.contains(w),
                c.autonomy.protected(bundle.as_deref()),
                transit_in_use(c, w),
            )
        });
        let subject = autonomy::Subject {
            protected,
            kept,
            in_use: transit.unwrap_or(in_use),
            pressed,
        };
        let again = autonomy::decide(
            crate::autonomy::mode(),
            autonomy::Crossing::UserWindow,
            subject,
            &hands,
        );
        if again != autonomy::Decision::Go {
            log::info!(
                "display {id}: window {w} ({app_name}) not taken: the mode decided {again:?} at the move"
            );
            return Err(ControlError::failed(format!(
                "the {app_name} window wasn't moved: the user changed the Autonomy Mode or started using it. Call place_window again to ask for it"
            )));
        }
        mode_check = Some((bundle, transit.is_some()));
    }
    let from_dock = home.as_ref().is_some_and(|h| h.minimized);
    let ticket = core.update(cx, |c, cx| {
        if !initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt)) {
            return Err(ended_during_lifetime_in(c, id, initial));
        }
        if request_seq.is_some_and(|seq| !c.is_current_window_request(id, seq)) {
            return Err(ControlError::failed(format!(
                "your request for the {app_name} window was withdrawn: you asked for another window"
            )));
        }
        if let Some(other) = c.displays.held_by(id, target, physical_on) {
            return Err(ControlError::with_code(
                HELD_ELSEWHERE,
                format!(
                    "the {app_name} window is now on {}; call place_window again",
                    other.label
                ),
            ));
        }
        let ticket = c
            .displays
            .hand_over(id, target, &authority, home)
            .map_err(|r| ControlError::failed(r.message(&app_name)))?;
        if let (Some(access), Some(text)) = (c.displays.access_mut(id), words.clone()) {
            access.last = Some(Instruction {
                action: ChatAction::Place,
                text,
            });
        }
        cx.notify();
        Ok(ticket)
    })?;
    // Block any older reopen return from moving this window while this Hand Over
    // is in flight (#413).
    let _handover_guard = begin_reopen_handover(target.window_id);
    let screen = MainThreadMarker::new().and_then(|mtm| app::screen_name(id, mtm));
    // The last word before the move, on the main thread, where revokes,
    // Takeovers and Take Backs happen.
    let confirmed = core.update(cx, |c, _| {
        let Some(live_flag) = initial.and_then(|(_, lt)| c.live_flag(id, lt)) else {
            if same_lifetime_in(c, id, initial) {
                c.displays.abandon_hand_over(id, &ticket);
            }
            return Err(ended_during_lifetime_in(c, id, initial));
        };
        if request_seq.is_some_and(|seq| !c.is_current_window_request(id, seq)) {
            c.displays.abandon_hand_over(id, &ticket);
            return Err(ControlError::failed(format!(
                "your request for the {app_name} window was withdrawn: you asked for another window"
            )));
        }
        let seq_guard = request_seq.map(|seq| (c.window_request_atomic(id), seq));
        match c.displays.confirm_hand_over(id, target, &ticket) {
            Ok(()) => Ok((c.forwarder(id), live_flag, seq_guard)),
            Err(refusal) => {
                c.displays.abandon_hand_over(id, &ticket);
                Err(match refusal {
                    Refusal::Takeover => ControlError::takeover(refusal.message(&app_name)),
                    _ => ControlError::failed(refusal.message(&app_name)),
                })
            }
        }
    });
    // Read with the confirmation: a Take Back after it bumps the count,
    // and the move then stays home.
    let seen = windows::times_returned(target.window_id);
    let (forwarder, live_flag, seq_guard) = match confirmed {
        Ok(triple) => triple,
        Err(err) => {
            core.update(cx, |_, cx| cx.notify());
            return Err(err);
        }
    };
    log::info!(
        "display {id}: window {} ({app_name}) handed over by {by}{}",
        target.window_id,
        words
            .as_deref()
            .map(|w| format!(" on the user's words {w:?}"))
            .unwrap_or_default()
    );
    let mode_moved = mode_check.is_some();
    let guard_auth = mode_check
        .as_ref()
        .map(|(bundle, in_transit)| MoveAuth::UserWindow {
            bundle: bundle.clone(),
            in_transit: *in_transit,
        });
    // A recovery takes only a window the user can't see: one that came onto
    // their screen meanwhile is theirs to give (#413).
    let require_off_screen = matches!(authority, Authority::Recover);
    let placed = off(cx, move || {
        windows::place_handed_over_if(
            target,
            id,
            screen.as_deref(),
            seen,
            require_off_screen,
            || {
                live_flag.load(std::sync::atomic::Ordering::Acquire)
                    && !forwarder.agent_stopped()
                    && seq_guard
                        .as_ref()
                        .is_none_or(|(a, s)| a.load(std::sync::atomic::Ordering::Acquire) == *s)
                    && mode_check.as_ref().is_none_or(|(b, in_transit)| {
                        crate::autonomy::user_window_allowed_now(
                            target.window_id,
                            b.as_deref(),
                            *in_transit,
                        )
                    })
            },
        )
    })
    .await;
    let mut recovered = placed.as_ref().ok().copied().unwrap_or_default();
    if let Err(e) = placed {
        let same_lt_now = core.read_with(cx, |c, _| same_lifetime_in(c, id, initial));
        let physically_on_id =
            same_lt_now && off(cx, move || windows::physically_on_display(id, target)).await;
        if !physically_on_id {
            let (ended_err, superseded) = core.update(cx, |c, cx| {
                let same_lt = same_lifetime_in(c, id, initial);
                let same_live =
                    initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt));
                if same_lt {
                    c.displays.abandon_hand_over(id, &ticket);
                    cx.notify();
                }
                (
                    (!same_live).then(|| ended_during_lifetime_in(c, id, initial)),
                    request_seq.is_some_and(|s| !c.is_current_window_request(id, s)),
                )
            });
            if let Some(err) = ended_err {
                return Err(err);
            }
            if superseded {
                return Err(ControlError::failed(format!(
                    "your request for the {app_name} window was withdrawn: you asked for another window"
                )));
            }
            if e == windows::NOW_ON_SCREEN {
                return Err(ControlError::with_code(NOW_ON_SCREEN, e));
            }
            if mode_moved && (e == "the display ended" || e == "cancelled") {
                return Err(ControlError::failed(format!(
                    "the {app_name} window wasn't moved: the user changed the Autonomy Mode or started using it. Call place_window again to ask for it"
                )));
            }
            return Err(ControlError::failed(format!(
                "could not move the {app_name} window: {e}"
            )));
        }
        // `AXPosition` already landed the window on display `id` before a
        // subsequent `AXSize` was cancelled: fall through to commit the
        // Handover record so ownership matches physical placement and the
        // window is never stranded without a return record (#414).
        recovered = windows::Recovered::default();
    }
    let docked = recovered.docked;
    let from_dock = from_dock || docked.is_some();
    let landed = core.update(cx, |c, cx| {
        let same_lt = same_lifetime_in(c, id, initial);
        let same_live = initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt));
        if same_lt {
            if let Some(frame) = docked {
                c.displays.note_docked(id, &ticket, frame);
            }
            // From another Space: it goes back there with its frame.
            if let Some(space) = recovered.space {
                c.displays.note_space(id, &ticket, space);
            }
            let landed = c.displays.commit_hand_over(id, &ticket, None);
            if !same_live {
                cx.notify();
                return Err(ended_during_lifetime_in(c, id, initial));
            }
            if landed && matches!(authority, Authority::User | Authority::Once) {
                // The user's own word for it: no longer a Kept Window.
                c.autonomy.release(target.window_id);
            }
            if landed {
                // Explicit or authorized Hand Over supersedes any earlier
                // background-reopen guard (#413).
                forget_reopened(target.window_id);
                // The app's late windows are the agent's to have, not to send
                // back, as after the user's own Hand Over.
                c.returning
                    .retain(|(d, k)| !(*d == id && k.pid() == target.pid));
                c.pending_returns.hand_over(id, target.pid);
                // Taken from the Transit Display: it closes once empty (ADR 0031).
                c.close_transit_if_empty(cx);
            }
            cx.notify();
            Ok(landed)
        } else {
            Err(ended_during_lifetime_in(c, id, initial))
        }
    })?;
    if !landed {
        return Err(ControlError::failed(format!(
            "the user took the {app_name} window back while it moved; it stays theirs"
        )));
    }
    guard_placed_with(core, target, id, guard_auth, request_seq, None, cx);
    Ok(Map::from_iter([
        ("handedOver".into(), Value::Bool(true)),
        ("by".into(), json!(by)),
        // The route, as `by`; and the mode it was decided in.
        ("authority".into(), json!(by)),
        (
            "autonomyMode".into(),
            json!(crate::autonomy::mode().as_str()),
        ),
        // Which of the app's windows came, and from where.
        ("windowId".into(), json!(target.window_id)),
        ("title".into(), json!(title)),
        ("fromDock".into(), json!(from_dock)),
    ]))
}

/// How long a wait for control's look at the display may take before it
/// tells the agent without a screenshot (ADR 0027).
const LOOK_LIMIT: Duration = Duration::from_secs(3);

/// A wait for control's look at display `id` after a Done Signal: the
/// whole display, as a screenshot call gives it. None when it can't be
/// taken; the wait still tells the news.
fn look_at(
    core: &Entity<Core>,
    id: DisplayId,
    cx: &mut AsyncApp,
) -> impl Future<Output = Option<Value>> + use<> {
    let size = core
        .read_with(cx, |c, _| c.displays.get(id).map(|d| (d.width, d.height)))
        .unwrap_or(DEFAULT_SIZE);
    let scale = shot_scale(size);
    let pixels = ((size.0 * scale).round(), (size.1 * scale).round());
    let shot = cx
        .background_executor()
        .spawn(async move { screenshot::display(id, pixels, Format::Jpeg, None).map(encode_shot) });
    async move {
        match shot.await {
            Ok(shot) => {
                let mut shot = shot.into_json();
                shot["scale"] = json!(scale);
                Some(shot)
            }
            Err(e) => {
                log::info!("display {id}: no screenshot for the Done Signal: {e}");
                None
            }
        }
    }
}

/// requestControl with `resume`: the agent ends the Takeover itself after
/// a Done Signal, having seen its step done (ADR 0027). The user sees the
/// Resumed card with Take Over.
fn resume_control(
    core: &Entity<Core>,
    id: DisplayId,
    signal: u64,
    why: String,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    use agent_screen_model::takeover_end::Refused;
    let resumed = core.update(cx, |c, cx| c.agent_resume(id, signal, &why, cx));
    match resumed {
        Ok(signal) => {
            crate::mac::recording::note(
                id,
                json!({ "action": "agentResumed", "signal": signal.tag(), "reason": why }),
            );
            if let Some(shell) = crate::ui::shell::current() {
                let _ = shell.update(cx, |shell, cx| shell.agent_resumed(id, why, cx));
            }
            Ok(json!({ "resumed": true, "signal": signal.tag() }))
        }
        Err(refused) => {
            log::info!(
                "display {id}: the agent's resume was refused: {}",
                refused.tag()
            );
            let mut out = json!({ "resumed": false, "refused": refused.tag() });
            if let Refused::RecentInput(ago) = refused {
                out["inputSecondsAgo"] = json!(ago.as_secs_f64());
            }
            Ok(out)
        }
    }
}

/// requestControl on the user's word: hand the display back, or take it
/// over for them. The same actions as the Viewer's buttons.
fn chat_control(
    core: &Entity<Core>,
    id: DisplayId,
    words: &str,
    control: Option<&str>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let words = access::user_instruction(words).map_err(ControlError::invalid)?;
    let to_user = match control {
        None | Some("agent") => false,
        Some("user") => true,
        Some(_) => return Err(ControlError::invalid("control must be agent or user")),
    };
    let action = if to_user {
        ChatAction::Pause
    } else {
        ChatAction::HandBack
    };
    let changed = core.update(cx, |c, cx| {
        let changed = if to_user {
            c.take_over(id, cx)
        } else {
            c.hand_back(id, cx)
        };
        if let Some(access) = c.displays.access_mut(id) {
            access.last = Some(Instruction {
                action,
                text: words.clone(),
            });
        }
        cx.notify();
        changed
    });
    log::info!(
        "display {id}: {} on the user's words as the agent relayed them: {words:?} (changed: {changed})",
        action.as_str()
    );
    Ok(json!({
        "control": if to_user { "user" } else { "agent" },
        "changed": changed,
    }))
}

/// The session's Window Access as the agent and scripts read it from
/// display `id`, with that display's Handovers and pause.
fn access_status(c: &Core, id: DisplayId) -> Value {
    let none = agent_screen_model::access::Access::default();
    let access = c.displays.access(id).unwrap_or(&none);
    let Some(d) = c.displays.get(id) else {
        return json!({ "scope": "none", "apps": [], "paused": false, "excluded": [], "handovers": [], "lastInstruction": null });
    };
    let shown = windows::all();
    let handovers: Vec<Value> = d
        .handovers()
        .into_iter()
        .map(|t| {
            let w = shown.iter().find(|w| w.target.window_id == t.window_id);
            json!({
                "windowId": t.window_id,
                "app": w.map(|w| w.app.clone()),
                "title": w.map(|w| w.title.clone()),
            })
        })
        .collect();
    json!({
        "scope": access.scope_name(),
        "apps": access.apps().iter().map(|a| json!({ "bundleId": a.bundle_id, "name": a.name })).collect::<Vec<_>>(),
        "paused": d.access_paused(),
        "excluded": access.excluded,
        "handovers": handovers,
        "lastInstruction": access.last.as_ref().map(|i| json!({ "action": i.action.as_str(), "text": i.text })),
    })
}

/// window_access: grant, revoke, return or status, on the user's word.
async fn window_access(
    core: &Entity<Core>,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let id = display(core, p, true, cx)?;
    let action = p
        .string("action")
        .ok_or_else(|| ControlError::invalid("action is required"))?;
    let words = p
        .string("userInstruction")
        .map(|w| access::user_instruction(&w))
        .transpose()
        .map_err(ControlError::invalid)?;
    let all = p.flag("all");
    let apps: Vec<String> =
        p.0.get("apps")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();
    let needs_words = || {
        ControlError::invalid(format!(
            "{action} needs userInstruction: the user's words from the chat"
        ))
    };
    let mut extra = Map::new();
    match action.as_str() {
        "status" => {}
        "grant" => {
            let words = words.clone().ok_or_else(needs_words)?;
            let resolved = if all {
                None
            } else {
                if apps.is_empty() {
                    return Err(ControlError::invalid("grant needs apps or all"));
                }
                let names = apps.clone();
                let found = off(cx, move || {
                    names
                        .into_iter()
                        .map(|n| app::identify(&n).ok_or(n))
                        .collect::<Vec<_>>()
                })
                .await;
                let missing: Vec<String> = found.iter().filter_map(|f| f.clone().err()).collect();
                if !missing.is_empty() {
                    return Err(ControlError::not_found(format!(
                        "no app named {} on this Mac; nothing was granted. Use the app's name as the Dock shows it, or its bundle id",
                        missing.join(", ")
                    )));
                }
                Some(found.into_iter().filter_map(Result::ok).collect::<Vec<_>>())
            };
            let changed = core.update(cx, |c, cx| {
                let access = c.displays.access_mut(id)?;
                let before = access.scope.clone();
                match resolved.clone() {
                    None => access.grant_all(),
                    Some(list) => access.grant_apps(list),
                }
                access.last = Some(Instruction {
                    action: ChatAction::Grant,
                    text: words.clone(),
                });
                let changed = access.scope != before;
                cx.notify();
                Some(changed)
            });
            log::info!(
                "display {id}: window access granted for {} on the user's words as the agent relayed them: {words:?}",
                if all {
                    "all apps".to_string()
                } else {
                    apps.join(", ")
                }
            );
            extra.insert("changed".into(), json!(changed.unwrap_or(false)));
        }
        "revoke" => {
            let granted: Vec<(String, Option<String>)> = core.read_with(cx, |c, _| {
                let access = c.displays.access(id).cloned();
                apps.iter()
                    .map(|a| (a.clone(), access.as_ref().and_then(|x| x.granted_id(a))))
                    .collect()
            });
            // Names the grant doesn't hold by name: their bundle ids.
            let ids: Vec<String> = off(cx, move || {
                granted
                    .into_iter()
                    .map(|(name, id)| {
                        id.or_else(|| app::identify(&name).map(|a| a.bundle_id))
                            .unwrap_or(name)
                    })
                    .collect()
            })
            .await;
            let changed = core.update(cx, |c, cx| {
                let access = c
                    .displays
                    .access_mut(id)
                    .ok_or_else(|| ControlError::failed("the display has ended"))?;
                let changed = access
                    .revoke((!ids.is_empty()).then_some(ids.as_slice()))
                    .map_err(ControlError::invalid)?;
                if let Some(text) = words.clone() {
                    access.last = Some(Instruction {
                        action: ChatAction::Revoke,
                        text,
                    });
                }
                cx.notify();
                Ok::<_, ControlError>(changed)
            })?;
            log::info!("display {id}: window access revoked by the agent (changed: {changed})");
            extra.insert("changed".into(), json!(changed));
        }
        "return" => {
            let words = words.clone().ok_or_else(needs_words)?;
            let wanted: Vec<u32> = match p.int("windowId") {
                Some(w) if !all => vec![w as u32],
                None if all => core.read_with(cx, |c, _| {
                    c.displays
                        .get(id)
                        .map(|d| d.handovers().iter().map(|t| t.window_id).collect())
                        .unwrap_or_default()
                }),
                _ => {
                    return Err(ControlError::invalid(
                        "return needs windowId or all, one of them",
                    ));
                }
            };
            let shell = crate::ui::shell::current().ok_or_else(|| ControlError::failed("no UI"))?;
            let mut returned = Vec::new();
            let mut stuck = Vec::new();
            // One at a time, each after the input queued before it.
            for window in wanted {
                let given = core.update(cx, |c, cx| {
                    let given = c.displays.return_handover(id, window);
                    if given.is_ok() {
                        if let Some(access) = c.displays.access_mut(id) {
                            access.last = Some(Instruction {
                                action: ChatAction::Return,
                                text: words.clone(),
                            });
                        }
                        cx.notify();
                    }
                    given
                });
                let given = match given {
                    Ok(given) => given,
                    Err(e) if !all => return Err(ControlError::not_found(e)),
                    Err(_) => continue,
                };
                let task = shell
                    .update(cx, |shell, cx| {
                        shell.send_home(given.target, id, Some(given), cx)
                    })
                    .map_err(|e| ControlError::failed(e.to_string()))?;
                if !task.await {
                    if !all {
                        return Err(ControlError::failed(format!(
                            "window {window} didn't leave your display, so it is still a Handover there. Tell the user; return can try again."
                        )));
                    }
                    stuck.push(window);
                    continue;
                }
                log::info!(
                    "display {id}: window {window} returned on the user's words as the agent relayed them: {words:?}"
                );
                returned.push(window);
            }
            extra.insert("returned".into(), json!(returned));
            if !stuck.is_empty() {
                extra.insert("stuck".into(), json!(stuck));
                // An older MCP passes this through beside its own note,
                // which says every window went back.
                extra.insert(
                    "warning".into(),
                    json!("The windows in stuck didn't leave your display and are still Handovers there. Tell the user; return can try again."),
                );
            }
        }
        other => {
            return Err(ControlError::invalid(format!(
                "action must be grant, revoke, return or status, not {other}"
            )));
        }
    }
    let mut status = core.read_with(cx, |c, _| access_status(c, id));
    if let Value::Object(map) = &mut status {
        map.extend(extra);
    }
    Ok(status)
}

/// Apply only an explicit frame request. The callback is the real AX writer
/// in frame_window and an offline capture in the geometry regression tests.
fn apply_frame_request(
    asked: FrameRequest,
    current: Rect,
    area: Rect,
    scale: f64,
    reserved_top: f64,
    set: impl FnOnce(Rect) -> Result<(), String>,
) -> Result<bool, String> {
    if asked.is_empty() {
        return Ok(false);
    }
    let frame = asked.resolve_with_top_inset(current, area, scale, reserved_top);
    set(frame)?;
    Ok(frame != asked.resolve(current, area, scale))
}

/// Give a window on display `id` the frame the agent asked for, if any, and
/// say where it ended up, in screenshot pixels: apps hold to their own
/// minimum and maximum sizes.
async fn frame_window(
    core: &Entity<Core>,
    id: DisplayId,
    initial: Option<(crate::model::DisplayKind, u64)>,
    target: WindowTarget,
    asked: FrameRequest,
    cx: &mut AsyncApp,
) -> Result<Map<String, Value>, ControlError> {
    let scale = display_scale(core, id, cx);
    // A window the user took back is theirs: no frame of the agent's
    // follows it home. A Take Back after this read bumps the count, and
    // the write in the window's lane then doesn't happen. Also verify the
    // display lifetime and capture its live flag so a write waiting on the
    // window lane aborts if the display ended, entered Review, or entered
    // Takeover.
    let (taken_back, forwarder, live_flag) = core.update(cx, |c, _| {
        let Some(live_flag) = initial.and_then(|(_, lt)| c.live_flag(id, lt)) else {
            return Err(ended_during_lifetime_in(c, id, initial));
        };
        let taken_back = c
            .displays
            .get(id)
            .is_none_or(|d| d.returned.contains(&target.window_id));
        Ok((taken_back, c.forwarder(id), live_flag))
    })?;
    if taken_back && !asked.is_empty() {
        return Err(ControlError::failed(
            "the user took the window back; it stays where they put it",
        ));
    }
    let seen = windows::times_returned(target.window_id);
    // Use the same main-thread policy as outside_menu_bar, not a second
    // hard-coded strip height. Empty frame requests still leave it unchanged.
    let reserved_top = crate::mac::menubar_height(id);
    let frame_live = live_flag.clone();
    let frame_forwarder = forwarder.clone();
    let frame = off(cx, move || {
        let area = cg::display_bounds(id);
        let now = || windows::find(target.window_id).map(|w| w.bounds);
        let closed = || "the window closed".to_string();
        let mut bounds = now().ok_or_else(closed)?;
        let before = bounds;
        // The frame written, when the app answered the write with an error.
        let mut refused = None;
        let constrained = apply_frame_request(asked, bounds, area, scale, reserved_top, |frame| {
            // `true` when the window had no AX element: the lock shield is
            // checked after the lane is released, as that may take 300 ms.
            let no_window = windows::write_frame_unless_returned(target.window_id, seen, || {
                let still_valid = || {
                    frame_live.load(std::sync::atomic::Ordering::Acquire)
                        && !frame_forwarder.agent_stopped()
                };
                if !still_valid() {
                    return Err("the display ended".to_string());
                }
                match ax::set_frame_asked_if(target, frame, still_valid) {
                    Err(ax::MoveError::Rejected) => refused = Some(frame),
                    Err(ax::MoveError::Cancelled) => return Err("the display ended".to_string()),
                    Err(ax::MoveError::NoWindow) => return Ok(true),
                    Err(e) => return Err(format!("could not set the window's frame: {e}")),
                    Ok(()) => {}
                }
                Ok(false)
            })?;
            if no_window {
                // The primitive doesn't check the lock shield (the Viewer's
                // drag recovery calls it too): ask here (#423).
                let why = ax::lock_shield_error_message().unwrap_or("no such window");
                return Err(format!("could not set the window's frame: {why}"));
            }
            Ok(())
        })?;
        if !asked.is_empty() {
            // Some apps, Electron's among them, answer a resize a moment
            // later: wait until two reads agree, up to half a second. An app
            // that answered with an error may be busy, with writes still
            // queued while its window stands still, so for it wait up to
            // 1.5 s while the window still has the frame it had.
            let reads = if refused.is_some() { 30 } else { 10 };
            let mut last = None;
            for _ in 0..reads {
                std::thread::sleep(Duration::from_millis(50));
                let read = now().ok_or_else(closed)?;
                let steady = last == Some(read);
                last = Some(read);
                let unchanged = refused.is_some_and(|frame| {
                    agent_screen_model::placement::frame_write(before, frame, read)
                        == agent_screen_model::placement::FrameWrite::Unchanged
                });
                if steady && !unchanged {
                    break;
                }
            }
            bounds = last.unwrap_or(bounds);
            let centre = (
                bounds.x + bounds.width / 2.0,
                bounds.y + bounds.height / 2.0,
            );
            if !area.contains(centre) {
                return Err(
                    "the app moved the window off the display after the frame was set".to_string(),
                );
            }
        }
        // An error from the app says only that some write failed: the frame
        // the window settled at says what it did (#167).
        if let Some(frame) = refused {
            let write = agent_screen_model::placement::frame_write(before, frame, bounds);
            log::info!(
                "window {}: the app answered a frame write with an error; {write:?}, at {bounds:?} for {frame:?}",
                target.window_id
            );
            if write == agent_screen_model::placement::FrameWrite::Unchanged {
                if let Some(why) = ax::lock_shield_error_message() {
                    return Err(format!("could not set the window's frame: {why}"));
                }
                let kept = frame_in_shot(bounds, area, scale);
                return Err(format!(
                    "could not set the window's frame: the app rejected the change, and the window kept its frame x {}, y {}, width {}, height {}",
                    kept.x, kept.y, kept.width, kept.height
                ));
            }
        }
        Ok::<_, String>((frame_in_shot(bounds, area, scale), constrained))
    })
    .await;
    let (frame, constrained) = frame.map_err(ControlError::failed)?;
    core.read_with(cx, |c, _| {
        if !initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt)) {
            return Err(ended_during_lifetime_in(c, id, initial));
        }
        Ok(())
    })?;
    if forwarder.agent_stopped() {
        return Err(ControlError::takeover(format!(
            "the user took over display {id}; the window was not raised. Call wait_for_control to wait until they hand it back."
        )));
    }
    // A window the agent placed goes above its app's other windows on the
    // display, as a click on it would put it (#342): a child window an app
    // opened behind its main window, or one moved here from the user's
    // screen, is otherwise only in get_window_state, not in a screenshot.
    if !taken_back {
        let raise_live = live_flag.clone();
        let raise_forwarder = forwarder.clone();
        let raised = off(cx, move || {
            windows::raise_on_display_if(target, id, seen, || {
                raise_live.load(std::sync::atomic::Ordering::Acquire)
                    && !raise_forwarder.agent_stopped()
            })
        })
        .await;
        if raised != agent_screen_model::placement::RaiseStep::Front {
            log::info!(
                "window {}: placed on display {id}, not raised: {raised:?}",
                target.window_id
            );
        }
    }
    Ok(Map::from_iter([
        ("frameConstrained".into(), json!(constrained)),
        (
            "window".into(),
            json!({
                "x": frame.x as i64,
                "y": frame.y as i64,
                "width": frame.width as i64,
                "height": frame.height as i64,
            }),
        ),
    ]))
}

#[derive(Clone)]
enum MoveAuth {
    /// Automatic Review Display transfer under YOLO (#414).
    Review(Option<String>),
    /// Post-placement retry of a Review Display transfer: also refuses to pull
    /// a bounced window while the user is pressing on it (ADR 0025, #414).
    ReviewRetry(Option<String>),
    /// Automatic User Window placement under Auto/YOLO (#414).
    UserWindow {
        bundle: Option<String>,
        in_transit: bool,
    },
    /// Mover-driven Window Turn transfer to a waiting session (#414).
    TurnWaiter(Option<String>),
}

impl MoveAuth {
    fn for_retry(self) -> Self {
        match self {
            MoveAuth::Review(b) | MoveAuth::ReviewRetry(b) => MoveAuth::ReviewRetry(b),
            MoveAuth::UserWindow { bundle, in_transit } => {
                MoveAuth::UserWindow { bundle, in_transit }
            }
            MoveAuth::TurnWaiter(b) => MoveAuth::TurnWaiter(b),
        }
    }

    fn allowed_now(&self, window: u32) -> bool {
        match self {
            MoveAuth::Review(b) => crate::autonomy::review_window_allowed_now(window, b.as_deref()),
            MoveAuth::ReviewRetry(b) => {
                !crate::mac::activity::pressed_on(window)
                    && crate::autonomy::review_window_allowed_now(window, b.as_deref())
            }
            MoveAuth::UserWindow { bundle, in_transit } => {
                crate::autonomy::user_window_allowed_now(window, bundle.as_deref(), *in_transit)
            }
            MoveAuth::TurnWaiter(b) => {
                crate::autonomy::unrestricted() || !crate::autonomy::is_protected_raw(b.as_deref())
            }
        }
    }
}

#[derive(Clone, Copy)]
enum ReopenCheck {
    None,
    /// Bound to a specific reopen token (`settle_following`, `guard_placed_with`,
    /// or a resolved stray placement). Never re-resolves to `None` if a newer
    /// Hand Over clears `REOPEN` (#413).
    Token(u64),
    /// Bound to a specific reopen token with a known source Agent Display
    /// `from`. `allow_from_source` lets the initial hop move off `from`;
    /// retries set `allow_from_source = false` while keeping `from` so
    /// rollback never marks a window still sitting on `from` as returned (#413).
    TokenFrom {
        token: u64,
        from: DisplayId,
        allow_from_source: bool,
    },
    /// Resolve once at the entry of a stray placement.
    IfReopened,
}

impl ReopenCheck {
    fn resolve_initial(self, target: WindowTarget) -> Self {
        match self {
            ReopenCheck::IfReopened => reopened_token(target)
                .map(ReopenCheck::Token)
                .unwrap_or(ReopenCheck::None),
            other => other,
        }
    }

    fn for_retry(self) -> Self {
        match self {
            ReopenCheck::TokenFrom { token, from, .. } => ReopenCheck::TokenFrom {
                token,
                from,
                allow_from_source: false,
            },
            other => other,
        }
    }

    /// `(token, source_display, allow_moving_from_source)`
    fn spec(self) -> Option<(u64, Option<DisplayId>, bool)> {
        match self {
            ReopenCheck::None | ReopenCheck::IfReopened => None,
            ReopenCheck::Token(tok) => Some((tok, None, false)),
            ReopenCheck::TokenFrom {
                token,
                from,
                allow_from_source,
            } => Some((token, Some(from), allow_from_source)),
        }
    }
}

const REOPEN_USER_TAKEN_MSG: &str =
    "the user activated or used the app since its window was reopened; it stays with them";

#[allow(clippy::too_many_arguments)]
async fn place_once_for_lifetime(
    core: &Entity<Core>,
    target: WindowTarget,
    id: DisplayId,
    initial: Option<(crate::model::DisplayKind, u64)>,
    move_auth: Option<MoveAuth>,
    review_source: Option<(DisplayId, bool)>,
    request_seq: Option<u64>,
    expected_record_serial: Option<u64>,
    own_handover_serial: Option<u64>,
    reopen_check: ReopenCheck,
    cx: &mut AsyncApp,
) -> Result<(), String> {
    let (forwarder, live_flag, seq_guard) = core.update(cx, |c, _| {
        let Some(live_flag) = initial.and_then(|(_, lt)| c.live_flag(id, lt)) else {
            return Err("the display ended".to_string());
        };
        if request_seq.is_some_and(|s| !c.is_current_window_request(id, s)) {
            return Err("your request was withdrawn: you asked for another window".to_string());
        }
        let seq_guard = request_seq.map(|s| (c.window_request_atomic(id), s));
        Ok((c.forwarder(id), live_flag, seq_guard))
    })?;
    let expected_record = initial
        .zip(expected_record_serial)
        .map(|((_, lt), ser)| (lt, ser));
    let screen = MainThreadMarker::new().and_then(|mtm| app::screen_name(id, mtm));
    let reopen_spec = reopen_check.resolve_initial(target).spec();
    let placed = cx
        .background_executor()
        .spawn(async move {
            let valid = move || {
                let fast_state_ok = || {
                    live_flag.load(std::sync::atomic::Ordering::Acquire)
                        && !forwarder.agent_stopped()
                        && seq_guard
                            .as_ref()
                            .is_none_or(|(a, s)| a.load(std::sync::atomic::Ordering::Acquire) == *s)
                        && expected_record.is_none_or(|(lt, ser)| {
                            windows::has_record_serial(
                                id,
                                lt,
                                target.window_id,
                                ser,
                                own_handover_serial,
                            )
                        })
                };
                if !fast_state_ok() {
                    return false;
                }
                // Run any blocking autonomy/OS probes BEFORE the final
                // fast ownership & reopen check so a Hand Over or onward
                // transfer during those probes cancels immediately (#413).
                if move_auth
                    .as_ref()
                    .is_some_and(|auth| !auth.allowed_now(target.window_id))
                {
                    return false;
                }
                let Some((tok, from_src, allow_from)) = reopen_spec else {
                    return fast_state_ok();
                };
                if !reopened_can_return(target, tok) {
                    return false;
                }
                let user_took = reopened_user_took_for(target, Some(tok));
                let allowed = !user_took
                    || (allow_from
                        && from_src.is_some_and(|src| {
                            windows::physically_on_display(src, target)
                                || windows::physically_on_display(id, target)
                        }));
                allowed && reopened_can_return(target, tok) && fast_state_ok()
            };
            match review_source {
                Some((src, true)) => {
                    windows::place_stranded_on_review_if(target, id, screen.as_deref(), src, valid)
                }
                Some((src, false)) => {
                    windows::place_from_review_if(target, id, screen.as_deref(), src, valid)
                }
                None => windows::place_for_agent_if(target, id, screen.as_deref(), valid),
            }
        })
        .await;
    if placed.is_err()
        && let Some((tok, from_src, _)) = reopen_spec
        && off(cx, move || reopened_user_took_for(target, Some(tok))).await
    {
        // Lane-serialized check & return if AXPosition landed on `id` before
        // AXSize cancelled, gated on `reopened_can_return` + active record
        // serial AFTER the source-display geometry check, and only returning
        // `true` when positively confirmed on a physical User Display (#413).
        let off_id_and_ours = off(cx, move || {
            windows::return_reopened_if(target, id, || {
                let owns_now = || {
                    reopened_can_return(target, tok)
                        && expected_record.is_none_or(|(lt, ser)| {
                            windows::has_record_serial(
                                id,
                                lt,
                                target.window_id,
                                ser,
                                own_handover_serial,
                            )
                        })
                };
                if !owns_now() {
                    return false;
                }
                if from_src.is_some_and(|src| windows::physically_on_display(src, target)) {
                    return false;
                }
                owns_now()
            })
        })
        .await;
        if off_id_and_ours {
            let committed = core.update(cx, |c, cx| {
                windows::try_in_window_lane(target.window_id, || {
                    if same_lifetime_in(c, id, initial)
                        && reopened_can_return(target, tok)
                        && c.displays.get(id).is_some_and(|d| {
                            d.handing_over_serial(target.window_id) == own_handover_serial
                                && expected_record_serial.is_none_or(|ser| {
                                    d.record_serial(target.window_id) == Some(ser)
                                })
                        })
                        && windows::confirmed_on_user_display(target)
                        && reopened_can_return(target, tok)
                    {
                        keep_reopened_with_user(c, id, target);
                        cx.notify();
                        true
                    } else {
                        false
                    }
                })
                .unwrap_or(false)
            });
            if committed {
                return Err(REOPEN_USER_TAKEN_MSG.into());
            }
        }
    }
    placed
}

/// Move a window onto display `id` and keep it there, stopping immediately
/// before any initial or retry move if display `id` no longer matches `initial`
/// (ended, entered Review, or was replaced by a new display with the same ID).
#[allow(clippy::too_many_arguments)]
async fn place_and_hold_for_lifetime_with(
    core: &Entity<Core>,
    target: WindowTarget,
    id: DisplayId,
    initial: Option<(crate::model::DisplayKind, u64)>,
    move_auth: Option<MoveAuth>,
    review_source: Option<(DisplayId, bool)>,
    request_seq: Option<u64>,
    expected_record_serial: Option<u64>,
    own_handover_serial: Option<u64>,
    reopen_check: ReopenCheck,
    cx: &mut AsyncApp,
) -> Result<(), String> {
    let reopen_check = reopen_check.resolve_initial(target);
    let mut outcome = place_once_for_lifetime(
        core,
        target,
        id,
        initial,
        move_auth.clone(),
        review_source,
        request_seq,
        expected_record_serial,
        own_handover_serial,
        reopen_check,
        cx,
    )
    .await;
    let mut moves = 1;
    let mut checks = 0;
    let mut stayed = 0;
    while outcome.is_ok() && !(checks >= 6 && stayed >= 2) {
        cx.background_executor()
            .timer(Duration::from_millis(250))
            .await;
        let still_live = core.read_with(cx, |c, _| {
            initial.is_some_and(|(_, lt)| {
                c.displays.is_same_live_display(id, lt)
                    && !c.displays.get(id).is_some_and(|d| d.takeover)
            })
        });
        if !still_live {
            return Err("the display ended".into());
        }
        checks += 1;
        if held(target, id, cx).await {
            stayed += 1;
            continue;
        }
        let retry_auth = move_auth.clone().map(MoveAuth::for_retry);
        if let Some(ref auth) = retry_auth {
            let auth = auth.clone();
            let allowed = off(cx, move || auth.allowed_now(target.window_id)).await;
            if !allowed {
                return Err("the Autonomy Mode or window protection changed".into());
            }
        }
        if request_seq
            .is_some_and(|s| !core.read_with(cx, |c, _| c.is_current_window_request(id, s)))
        {
            return Err("your request was withdrawn: you asked for another window".into());
        }
        if moves == 4 {
            return Err(
                "it kept going back to the user's screen, moved there by its app or by AeroSpace"
                    .into(),
            );
        }
        log::info!(
            "window {} left display {id} after place_window; placing again",
            target.window_id
        );
        moves += 1;
        stayed = 0;
        outcome = place_once_for_lifetime(
            core,
            target,
            id,
            initial,
            retry_auth,
            None,
            request_seq,
            expected_record_serial,
            own_handover_serial,
            reopen_check.for_retry(),
            cx,
        )
        .await;
    }
    if outcome.is_ok() {
        let still_live = core.read_with(cx, |c, _| {
            initial.is_some_and(|(_, lt)| {
                c.displays.is_same_live_display(id, lt)
                    && !c.displays.get(id).is_some_and(|d| d.takeover)
            })
        });
        if !still_live {
            return Err("the display ended".into());
        }
    }
    // The window primitives don't check the lock shield (the Viewer and
    // background tidies call them too): ask once here, for the agent (#423).
    match outcome {
        Err(e) if e != "the display ended" => match off(cx, ax::lock_shield_error_message).await {
            Some(why) => Err(format!("{e}: {why}")),
            None => Err(e),
        },
        outcome => outcome,
    }
}

/// Move a window onto display `id` and keep it there. AeroSpace can lay
/// the window out again in the user's workspace right after a display
/// appears (`windows::kept_on`), and an app can put it back on its own
/// screen: watch it for 1.5 s and move it back each time. Done once it has
/// stayed 0.5 s since the last move (#47).
pub(crate) async fn place_and_hold(
    target: WindowTarget,
    id: DisplayId,
    cx: &mut AsyncApp,
) -> Result<(), String> {
    let mut outcome = place(target, id, cx).await;
    let mut moves = 1;
    let mut checks = 0;
    let mut stayed = 0;
    while outcome.is_ok() && !(checks >= 6 && stayed >= 2) {
        cx.background_executor()
            .timer(Duration::from_millis(250))
            .await;
        checks += 1;
        if held(target, id, cx).await {
            stayed += 1;
            continue;
        }
        if moves == 4 {
            return Err(
                "it kept going back to the user's screen, moved there by its app or by AeroSpace"
                    .into(),
            );
        }
        log::info!(
            "window {} left display {id} after place_window; placing again",
            target.window_id
        );
        moves += 1;
        stayed = 0;
        outcome = place(target, id, cx).await;
    }
    outcome
}

/// place_window for a window on `from`, another live display of the same
/// Agent Session: a Placement between the session's own displays, never a
/// Window Request. The window's record goes with it, so a Handover stays a
/// Handover and still goes home when its new display ends (ADR 0016).
async fn move_between_own(
    core: &Entity<Core>,
    from: DisplayId,
    to: DisplayId,
    to_initial: Option<(crate::model::DisplayKind, u64)>,
    target: WindowTarget,
    asked: FrameRequest,
    cx: &mut AsyncApp,
) -> Reply {
    if core.read_with(cx, |c, _| c.displays.get(from).is_some_and(|d| d.takeover)) {
        return Err(ControlError::takeover(format!(
            "window {} is on your display {from}, which the user is operating. Call wait_for_control on display {from}, or ask the user to hand it back",
            target.window_id
        )));
    }
    let moved = core.update(cx, |c, cx| {
        if !to_initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(to, lt)) {
            return Err(ended_during_lifetime_in(c, to, to_initial));
        }
        cx.notify();
        c.displays
            .move_between(from, to, target, true)
            .map_err(ControlError::failed)
    })?;
    let captured_reopen_token = reopened_token(target);
    let move_reopen = match captured_reopen_token {
        Some(token) => ReopenCheck::TokenFrom {
            token,
            from,
            allow_from_source: true,
        },
        None => ReopenCheck::None,
    };
    if let Err(e) = place_and_hold_for_lifetime_with(
        core,
        target,
        to,
        to_initial,
        None,
        None,
        None,
        Some(moved.to_serial),
        None,
        move_reopen,
        cx,
    )
    .await
    {
        let same_lt_now = core.read_with(cx, |c, _| same_lifetime_in(c, to, to_initial));
        let physically_on_to =
            same_lt_now && off(cx, move || windows::physically_on_display(to, target)).await;
        let ended_err = core.update(cx, |c, cx| {
            let same_lt = same_lifetime_in(c, to, to_initial);
            let same_live =
                to_initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(to, lt));
            if same_lt && !physically_on_to {
                c.displays.undo_move(moved);
                cx.notify();
            }
            (!same_live).then(|| ended_during_lifetime_in(c, to, to_initial))
        });
        if let Some(err) = ended_err {
            return Err(err);
        }
        return Err(ControlError::failed(format!(
            "could not move window {} from display {from}: {e}",
            target.window_id
        )));
    }
    core.read_with(cx, |c, _| {
        if !to_initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(to, lt)) {
            return Err(ended_during_lifetime_in(c, to, to_initial));
        }
        Ok(())
    })?;
    log::info!(
        "window {} moved from display {from} to display {to}, both of one session",
        target.window_id
    );
    guard_placed_with(core, target, to, None, None, captured_reopen_token, cx);
    let mut reply = frame_window(core, to, to_initial, target, asked, cx).await?;
    reply.insert("movedFrom".into(), json!(from));
    Ok(reply)
}

/// Record a window Agent Screen put on a display, returning its record serial.
fn claim(
    core: &Entity<Core>,
    id: DisplayId,
    target: WindowTarget,
    origin: Origin,
    cx: &mut AsyncApp,
) -> Option<u64> {
    core.update(cx, |c, cx| {
        let serial = c.displays.claim_on(id, target, origin, None);
        if serial.is_some() {
            cx.notify();
        }
        serial
    })
}

/// Refuse agent pointer input at `at` on `id` if the visibly topmost window
/// there is recorded on another display, naming that holder instead of
/// operating its window or clicking through to a hidden window below (`M2`).
async fn guard_agent_point(
    core: &Entity<Core>,
    id: DisplayId,
    at: (f64, f64),
    cx: &mut AsyncApp,
) -> Result<(), ControlError> {
    guard_prompt_point(id, at, cx).await?;
    let Some((target, owner_display)) =
        off(cx, move || crate::mac::input::foreign_window_at(id, at)).await
    else {
        return Ok(());
    };
    Err(foreign_point_error(core, id, target, owner_display, cx))
}

/// A macOS prompt at `at` belongs to the user (#356): no press of the
/// agent's goes to it, and it goes to the user's main display now rather
/// than at the watcher's next look.
async fn guard_prompt_point(
    id: DisplayId,
    at: (f64, f64),
    cx: &mut AsyncApp,
) -> Result<(), ControlError> {
    let Some(prompt) = off(cx, move || {
        let prompt = crate::mac::alerts::prompt_at(at)?;
        let moved = crate::mac::alerts::send_home(&[id]);
        log::info!("refused an agent's press on the system prompt {prompt}; moved {moved:?}");
        Some(prompt)
    })
    .await
    else {
        return Ok(());
    };
    Err(ControlError::failed(format!(
        "a macOS prompt ({prompt}) is at that point. macOS's prompts belong to the user, so nothing was sent, and Agent Screen moved it to the user's screen. If your task needs it answered, call request_help and ask the user to answer it."
    )))
}

/// An accessibility action on a macOS prompt is refused as a press on it
/// is (#356): the prompt goes to the user's main display now.
async fn guard_prompt_window(
    id: DisplayId,
    target: WindowTarget,
    cx: &mut AsyncApp,
) -> Result<(), ControlError> {
    let Some(prompt) = off(cx, move || {
        let prompt = crate::mac::alerts::prompt_window(target)?;
        let moved = crate::mac::alerts::send_home(&[id]);
        log::info!("refused an agent's action on the system prompt {prompt}; moved {moved:?}");
        Some(prompt)
    })
    .await
    else {
        return Ok(());
    };
    Err(ControlError::failed(format!(
        "that window is a macOS prompt ({prompt}). macOS's prompts belong to the user, so nothing was done, and Agent Screen moved it to the user's screen. If your task needs it answered, call request_help and ask the user to answer it."
    )))
}

fn foreign_point_error(
    core: &Entity<Core>,
    id: DisplayId,
    target: WindowTarget,
    owner_display: DisplayId,
    cx: &AsyncApp,
) -> ControlError {
    let holder_label = core.read_with(cx, |c, _| {
        let now_ms = c.elapsed_ms();
        c.displays
            .held_by_at(id, target, Some(owner_display), now_ms)
            .map(|h| h.label)
            .or_else(|| c.displays.get(owner_display).map(|d| d.label()))
    });
    ControlError::failed(held::foreign_top_window_message(
        id,
        owner_display,
        holder_label.as_deref(),
    ))
}

/// Move a window onto a display, off the main thread.
async fn held(target: WindowTarget, id: DisplayId, cx: &mut AsyncApp) -> bool {
    let screen = MainThreadMarker::new().and_then(|mtm| app::screen_name(id, mtm));
    cx.background_executor()
        .spawn(async move { windows::held(target, id, screen.as_deref()) })
        .await
}

/// Move a window onto a display for the agent, off the main thread. A
/// window the user took back stays where it went.
pub async fn place(target: WindowTarget, id: DisplayId, cx: &mut AsyncApp) -> Result<(), String> {
    let screen = MainThreadMarker::new().and_then(|mtm| app::screen_name(id, mtm));
    cx.background_executor()
        .spawn(async move { windows::place_for_agent(target, id, screen.as_deref()) })
        .await
}

/// One action on an accessibility element. AX actions reach background apps
/// without focusing them; clicks go through the input forwarder at the
/// element's center.
#[allow(clippy::too_many_arguments)]
async fn act(
    core: &Entity<Core>,
    id: DisplayId,
    window: WindowTarget,
    action: &str,
    element: &ax::Element,
    value: Option<String>,
    forwarder: crate::mac::input::Forwarder,
    cx: &mut AsyncApp,
) -> Result<Option<String>, ControlError> {
    let mut note = None;
    let bounds = cg::display_bounds(id);
    let stopped_before = || {
        ControlError::takeover(format!(
            "the user took over display {id} during {action}, and nothing was sent. Call wait_for_control to wait until they hand it back."
        ))
    };
    let stopped_after = || {
        ControlError::takeover(format!(
            "the user took over display {id} during {action}, and nothing more was sent; the action may already have taken effect. Call wait_for_control to wait until they hand it back."
        ))
    };
    if forwarder.agent_stopped() {
        return Err(stopped_before());
    }
    // Each AX call blocks until the app answers, up to the 1 s timeout,
    // and an action that opens a modal holds it all that time.
    let off_main = async |cx: &mut AsyncApp, work: Box<dyn FnOnce(&ax::Element) -> bool + Send>| {
        let element = ax::Sendable(element.clone());
        cx.background_executor()
            .spawn(async move { work(element.get()) })
            .await
    };
    let frame = {
        let element = ax::Sendable(element.clone());
        cx.background_executor()
            .spawn(async move { ax::frame(element.get()) })
            .await
    };
    if forwarder.agent_stopped() {
        return Err(stopped_before());
    }
    let center = frame.map(|f| f.mid()).filter(|c| bounds.contains(*c));
    let perform = async |name: &'static str, cx: &mut AsyncApp| -> Result<bool, ControlError> {
        if forwarder.agent_stopped() {
            return Err(stopped_before());
        }
        if let Some(c) = center {
            show_pointer(core, id, c, true, cx);
        }
        let stop_check = forwarder.clone();
        let done = off_main(
            cx,
            Box::new(move |e| {
                if stop_check.agent_stopped() {
                    return false;
                }
                ax::try_action_if(e, name, || !stop_check.agent_stopped()).unwrap_or(false)
            }),
        )
        .await;
        if forwarder.agent_stopped() {
            return Err(if done {
                stopped_after()
            } else {
                stopped_before()
            });
        }
        Ok(done)
    };
    // The window the click went to, if any.
    // `own`: the element's own windows, for a click that stands for its
    // press, which goes out only to one of them.
    let click = async |button: Button,
                       count: i64,
                       own: Option<Vec<u32>>,
                       cx: &mut AsyncApp|
           -> Result<Option<WindowTarget>, ControlError> {
        if forwarder.agent_stopped() {
            return Err(stopped_input(id, "the click", false));
        }
        let c = center.ok_or_else(|| {
            ControlError::failed("the element has no visible frame on the display")
        })?;
        shared_app::posted_press_allowed(c, "click", cx).await?;
        if forwarder.agent_stopped() {
            return Err(stopped_input(id, "the click", false));
        }
        show_pointer(core, id, c, true, cx);
        let clicked = forwarder
            .click_in(c, button, count, Default::default(), own, true, None)
            .await;
        if clicked.stopped {
            return Err(stopped_input(id, "the click", clicked.hit.is_some()));
        }
        if clicked.hit.is_none()
            && let Some(busy) = app_busy(core, &forwarder, cx).await
        {
            return Err(busy);
        }
        match clicked.end() {
            // The user went back to their window of the app during the
            // wait before the press: nothing was sent, and it waits in the
            // Input Queue as a click (`element_action`).
            ClickEnd::Wait => Err(shared_app::took_focus(clicked.front_took.unwrap_or(window))),
            // A double click cut after its first press: final, never
            // queued, so it is never pressed more times than asked.
            ClickEnd::Partial => Err(shared_app::partial_click(count)),
            ClickEnd::Sent | ClickEnd::Nothing => Ok(clicked.hit),
        }
    };
    // A click that stands for a press: it goes out only while the window
    // at the element's center is the element's own, checked as the press
    // goes out, and None means nothing was sent.
    let press_click = async |cx: &mut AsyncApp| -> Result<(), ControlError> {
        let (_, own) = element_center(element, window, center, cx).await;
        if click(Button::Left, 1, Some(own), cx).await?.is_none() {
            return Err(ControlError::failed(
                "as the click went out, the window at the element's center was not the element's own, or there was none, so nothing was sent and the element was not pressed. Take a screenshot and get_window_state before you retry",
            ));
        }
        Ok(())
    };
    match action {
        "press" => {
            // Dia answers AXPress with success on an element that lists
            // none and does nothing (#219): such a press is a click.
            let listed = off_main(
                cx,
                Box::new(|e| ax::actions(e).iter().any(|a| a == "AXPress")),
            )
            .await;
            let (front, _) = shared_app::front(window, cx).await;
            let user_window = !listed
                && front == Front::FocusUnknown
                && shared_app::user_window(window.pid, cx).await;
            let at = match listed {
                true => Center::Window,
                false => element_center(element, window, center, cx).await.0,
            };
            match element_press(listed, front, user_window, at) {
                ElementPress::Ax => {
                    if !perform("AXPress", cx).await? {
                        press_click(cx).await?;
                    }
                }
                ElementPress::PostedClick => {
                    press_click(cx).await?;
                    note = Some(UNLISTED_PRESS_NOTE.to_string());
                }
                ElementPress::WaitForFront => {
                    return Err(shared_app::unlisted_press(window, cx).await);
                }
                ElementPress::Refuse(at) => {
                    return Err(ControlError::failed(format!(
                        "the element lists no accessibility press, so it takes a click at its center, and nothing was sent: {}.",
                        unreachable_center(at)
                    )));
                }
            }
        }
        "click" => _ = click(Button::Left, 1, None, cx).await?,
        "double_click" => _ = click(Button::Left, 2, None, cx).await?,
        "right_click" => _ = click(Button::Right, 1, None, cx).await?,
        "show_menu" => {
            if !perform("AXShowMenu", cx).await? {
                click(Button::Right, 1, None, cx).await?;
            }
        }
        "focus" => {
            if forwarder.agent_stopped() {
                return Err(stopped_before());
            }
            let stop_check = forwarder.clone();
            let item = ax::Sendable(element.clone());
            let focused = off(cx, move || {
                if stop_check.agent_stopped() {
                    return None;
                }
                ax::set_attribute_result_if(
                    item.get(),
                    "AXFocused",
                    objc2_core_foundation::CFBoolean::new(true),
                    || !stop_check.agent_stopped(),
                )
            })
            .await;
            match focused {
                None => {
                    if forwarder.agent_stopped() {
                        return Err(stopped_before());
                    }
                    return Err(ControlError::failed("the element cannot take focus"));
                }
                Some(ax::Action::NotTaken) => {
                    if forwarder.agent_stopped() {
                        return Err(stopped_before());
                    }
                    return Err(ControlError::failed("the element cannot take focus"));
                }
                Some(ax::Action::Done) => {
                    if forwarder.agent_stopped() {
                        return Err(stopped_after());
                    }
                }
                Some(ax::Action::Unsure(err)) => {
                    if forwarder.agent_stopped() {
                        return Err(stopped_after());
                    }
                    return Err(ControlError::failed(format!(
                        "the focus write may have taken effect, but macOS could not confirm it ({err:?}); take a screenshot before retrying"
                    )));
                }
            }
        }
        "set_value" => {
            let value =
                value.ok_or_else(|| ControlError::invalid("value is required for set_value"))?;
            let mut access = AxValues {
                secure: false,
                started: Instant::now(),
                core,
                element,
                window,
                forwarder,
                bounds,
                id,
                cx,
            };
            note = super::values::set_value(&mut access, id, &value).await?;
        }
        "insert_text" => {
            let value =
                value.ok_or_else(|| ControlError::invalid("value is required for insert_text"))?;
            // Replacing the selection through accessibility is a paste that
            // needs no focus and no pasteboard.
            let stopped = forwarder.clone();
            enum InsertAttempt {
                StoppedBeforeWrite,
                Refused,
                Polled(super::values::InsertOutcome),
            }
            let item = ax::Sendable(element.clone());
            let attempt = off(cx, move || {
                let e = item.get();
                if stopped.agent_stopped() {
                    return InsertAttempt::StoppedBeforeWrite;
                }
                // Keep ONE AX read in flight bounded strictly by the absolute
                // deadline without mutating the shared element's messaging
                // timeout, while checking Takeover every `READ_SLICE`. Sends
                // `AXValue` immediately before reading `AXSelectedTextRange` so
                // a slow selection read never discards an already-valid value
                // baseline.
                enum AxReadMsg {
                    Value(ax::StringRead),
                    Selection(Option<(usize, usize)>),
                }
                struct InFlightAxRead {
                    item: ax::Sendable,
                    req_tx: Option<std::sync::mpsc::SyncSender<(Instant, bool)>>,
                    resp_rx: Option<std::sync::mpsc::Receiver<AxReadMsg>>,
                    poisoned: bool,
                }
                impl InFlightAxRead {
                    fn new(e: &ax::Element) -> Self {
                        Self {
                            item: ax::Sendable(e.clone()),
                            req_tx: None,
                            resp_rx: None,
                            poisoned: false,
                        }
                    }

                    fn recv_bounded(
                        &mut self,
                        deadline: Instant,
                        stopped: &dyn Fn() -> bool,
                    ) -> Option<AxReadMsg> {
                        let resp_rx = self.resp_rx.as_ref()?;
                        loop {
                            if stopped() {
                                self.poisoned = true;
                                return None;
                            }
                            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                                self.poisoned = true;
                                return None;
                            };
                            match resp_rx.recv_timeout(left.min(super::values::READ_SLICE)) {
                                Ok(msg) => {
                                    if stopped() || Instant::now() >= deadline {
                                        self.poisoned = true;
                                        return None;
                                    }
                                    return Some(msg);
                                }
                                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                                    self.poisoned = true;
                                    return None;
                                }
                            }
                        }
                    }

                    fn read_with_selection(
                        &mut self,
                        deadline: Instant,
                        with_selection: bool,
                        stopped: &dyn Fn() -> bool,
                    ) -> (ax::StringRead, Option<(usize, usize)>) {
                        if self.poisoned || stopped() || Instant::now() >= deadline {
                            return (ax::StringRead::Unavailable, None);
                        }
                        if self.req_tx.is_none() {
                            let (req_tx, req_rx) =
                                std::sync::mpsc::sync_channel::<(Instant, bool)>(1);
                            let (resp_tx, resp_rx) = std::sync::mpsc::sync_channel::<AxReadMsg>(2);
                            let item = ax::Sendable(self.item.get().clone());
                            let spawned = std::thread::Builder::new()
                                .name("ax-value-read".into())
                                .spawn(move || {
                                    while let Ok((deadline, with_selection)) = req_rx.recv() {
                                        let val = ax::try_string_attribute_until(
                                            item.get(),
                                            "AXValue",
                                            deadline,
                                        );
                                        let want_sel = with_selection
                                            && matches!(val, ax::StringRead::Text(_));
                                        if resp_tx.send(AxReadMsg::Value(val)).is_err() {
                                            break;
                                        }
                                        if want_sel {
                                            let sel = if Instant::now() < deadline {
                                                ax::selected_range(item.get())
                                            } else {
                                                None
                                            };
                                            if resp_tx.send(AxReadMsg::Selection(sel)).is_err() {
                                                break;
                                            }
                                        }
                                    }
                                });
                            if spawned.is_err() {
                                self.poisoned = true;
                                return (ax::StringRead::Unavailable, None);
                            }
                            self.req_tx = Some(req_tx);
                            self.resp_rx = Some(resp_rx);
                        }
                        let Some(req_tx) = self.req_tx.as_ref() else {
                            return (ax::StringRead::Unavailable, None);
                        };
                        if req_tx.send((deadline, with_selection)).is_err() {
                            self.poisoned = true;
                            return (ax::StringRead::Unavailable, None);
                        }
                        let Some(AxReadMsg::Value(val)) = self.recv_bounded(deadline, stopped)
                        else {
                            return (ax::StringRead::Unavailable, None);
                        };
                        let sel = if with_selection && matches!(val, ax::StringRead::Text(_)) {
                            match self.recv_bounded(deadline, stopped) {
                                Some(AxReadMsg::Selection(sel)) => sel,
                                _ => None,
                            }
                        } else {
                            None
                        };
                        (val, sel)
                    }

                    fn read(
                        &mut self,
                        deadline: Instant,
                        stopped: &dyn Fn() -> bool,
                    ) -> ax::StringRead {
                        self.read_with_selection(deadline, false, stopped).0
                    }
                }
                let mut reader = InFlightAxRead::new(e);
                let baseline_deadline = Instant::now() + Duration::from_millis(200);
                let (before, before_selection) =
                    reader
                        .read_with_selection(baseline_deadline, true, &|| stopped.agent_stopped());
                if stopped.agent_stopped() {
                    return InsertAttempt::StoppedBeforeWrite;
                }
                let secure = ax::is_secure_field(e);
                if !ax::settable(e, "AXSelectedText") {
                    return InsertAttempt::Refused;
                }
                if stopped.agent_stopped() {
                    return InsertAttempt::StoppedBeforeWrite;
                }
                // Use `set_attribute_result_if` so Takeover during the App Turn
                // wait aborts before touching Accessibility, while uncertain
                // errors/timeouts still run readback and never report success
                // without positive text confirmation.
                let write_confirmed = match ax::set_attribute_result_if(
                    e,
                    "AXSelectedText",
                    &objc2_core_foundation::CFString::from_str(&value),
                    || !stopped.agent_stopped(),
                ) {
                    None if stopped.agent_stopped() => return InsertAttempt::StoppedBeforeWrite,
                    None | Some(ax::Action::NotTaken) => return InsertAttempt::Refused,
                    Some(ax::Action::Done) => true,
                    Some(ax::Action::Unsure(_)) => {
                        if stopped.agent_stopped() {
                            return InsertAttempt::Polled(super::values::InsertOutcome::Stopped);
                        }
                        false
                    }
                };
                if reader.poisoned {
                    reader = InFlightAxRead::new(e);
                }
                let started = Instant::now();
                let readback_deadline = started + super::values::INSERT_BUDGET;
                let outcome = super::values::inserted_read(
                    &before,
                    before_selection,
                    &value,
                    secure,
                    write_confirmed,
                    |_budget| reader.read(readback_deadline, &|| stopped.agent_stopped()),
                    std::thread::sleep,
                    || started.elapsed(),
                    || stopped.agent_stopped(),
                );
                InsertAttempt::Polled(outcome)
            })
            .await;
            match attempt {
                InsertAttempt::StoppedBeforeWrite => {
                    return Err(ControlError::takeover(format!(
                        "the user took over display {id} during insert_text, and nothing was sent. Call wait_for_control to wait until they hand it back."
                    )));
                }
                InsertAttempt::Polled(super::values::InsertOutcome::Stopped) => {
                    return Err(ControlError::takeover(format!(
                        "the user took over display {id} during insert_text, and nothing more was sent; the text may already be in. Call wait_for_control to wait until they hand it back."
                    )));
                }
                InsertAttempt::Polled(super::values::InsertOutcome::Applied) => {
                    if forwarder.agent_stopped() {
                        return Err(ControlError::takeover(format!(
                            "the user took over display {id} during insert_text, and nothing more was sent; the text may already be in. Call wait_for_control to wait until they hand it back."
                        )));
                    }
                }
                InsertAttempt::Polled(super::values::InsertOutcome::ChangedOther) => {
                    if forwarder.agent_stopped() {
                        return Err(ControlError::takeover(format!(
                            "the user took over display {id} during insert_text, and nothing more was sent; the text may already be in. Call wait_for_control to wait until they hand it back."
                        )));
                    }
                    return Err(ControlError::failed(
                        "inserted text into the element and its value changed or became unreadable without confirming the exact text; inspect the field before retrying so text isn't typed twice",
                    ));
                }
                InsertAttempt::Polled(super::values::InsertOutcome::TimedOut) => {
                    if forwarder.agent_stopped() {
                        return Err(ControlError::takeover(format!(
                            "the user took over display {id} during insert_text, and nothing more was sent; the text may already be in. Call wait_for_control to wait until they hand it back."
                        )));
                    }
                    return Err(ControlError::failed(
                        "inserted text into the element, but Accessibility timed out verifying the updated value; inspect the field before retrying so text isn't typed twice",
                    ));
                }
                InsertAttempt::Polled(super::values::InsertOutcome::WriteUncertain) => {
                    if forwarder.agent_stopped() {
                        return Err(ControlError::takeover(format!(
                            "the user took over display {id} during insert_text, and nothing more was sent; the text may already be in. Call wait_for_control to wait until they hand it back."
                        )));
                    }
                    return Err(ControlError::failed(
                        "Accessibility reported an error or timeout while inserting text and did not confirm the updated value; inspect the field before retrying so text isn't typed twice",
                    ));
                }
                InsertAttempt::Refused
                | InsertAttempt::Polled(super::values::InsertOutcome::Unchanged) => {
                    return Err(ControlError::failed(
                        "the element takes no inserted text; focus it and type instead",
                    ));
                }
            }
        }
        "increment" | "decrement" => {
            if forwarder.agent_stopped() {
                return Err(stopped_before());
            }
            let name = if action == "increment" {
                "AXIncrement"
            } else {
                "AXDecrement"
            };
            let stop_check = forwarder.clone();
            let item = ax::Sendable(element.clone());
            let answer = off(cx, move || {
                if stop_check.agent_stopped() {
                    return None;
                }
                ax::action_result_if(item.get(), name, || !stop_check.agent_stopped())
            })
            .await;
            match answer {
                None => {
                    if forwarder.agent_stopped() {
                        return Err(stopped_before());
                    }
                    return Err(ControlError::failed(format!(
                        "Accessibility did not confirm {action}. The control may not support it, or the app may have acted before its response timed out. Inspect the current value before retrying; no fallback click was sent."
                    )));
                }
                Some(ax::Action::NotTaken) => {
                    if forwarder.agent_stopped() {
                        return Err(stopped_before());
                    }
                    return Err(ControlError::failed(format!(
                        "Accessibility did not confirm {action}. The control may not support it, or the app may have acted before its response timed out. Inspect the current value before retrying; no fallback click was sent."
                    )));
                }
                Some(ax::Action::Done) => {
                    if forwarder.agent_stopped() {
                        return Err(stopped_after());
                    }
                }
                Some(ax::Action::Unsure(_)) => {
                    if forwarder.agent_stopped() {
                        return Err(stopped_after());
                    }
                    return Err(ControlError::failed(format!(
                        "Accessibility did not confirm {action}. The control may not support it, or the app may have acted before its response timed out. Inspect the current value before retrying; no fallback click was sent."
                    )));
                }
            }
        }
        "scroll_into_view" => {
            if !perform("AXScrollToVisible", cx).await? {
                return Err(ControlError::failed("the element cannot scroll into view"));
            }
        }
        other => return Err(ControlError::invalid(format!("unknown action {other}"))),
    }
    Ok(note)
}

/// The window an element is in, and its host process. Falls back to the
/// inspected `fallback` window when the element sits inside an `AXSheet` or a
/// hosted `.xpc`/`.appex` view whose `AXWindow` is unnumbered or off-screen
/// (#205).
fn popup_window(element: &ax::Element, fallback: WindowTarget) -> Option<WindowTarget> {
    let window_id = ax::enclosing_window_id(element)
        .or_else(|| ax::element_attribute(element, "AXWindow").and_then(|w| ax::window_id(&w)));
    if let Some(window_id) = window_id
        && cg::window_bounds(window_id).is_some()
        && let Some(pid) = ax::pid_of(element)
    {
        if pid != fallback.pid && cg::is_remote_view_service(pid) {
            return Some(fallback);
        }
        return Some(WindowTarget { pid, window_id });
    }
    if ax::belongs(element, fallback, false) == Some(true) {
        return Some(fallback);
    }
    None
}

/// set_value's AX and input calls on one element, each off the main
/// thread, as an app may take up to the 1 s timeout to answer.
struct AxValues<'a> {
    /// Whether the element is a password field (by role or subrole), known once
    /// `role` ran.
    secure: bool,
    started: Instant,
    core: &'a Entity<Core>,
    element: &'a ax::Element,
    window: WindowTarget,
    forwarder: crate::mac::input::Forwarder,
    bounds: Rect,
    id: DisplayId,
    cx: &'a mut AsyncApp,
}

impl super::values::ValueAccess for AxValues<'_> {
    async fn role(&mut self) -> Option<String> {
        let item = ax::Sendable(self.element.clone());
        let (role, secure) = off(self.cx, move || {
            (
                ax::string_attribute(item.get(), "AXRole"),
                ax::is_secure_field(item.get()),
            )
        })
        .await;
        self.secure = secure;
        role
    }

    fn now(&self) -> Duration {
        self.started.elapsed()
    }

    fn is_secure(&self) -> bool {
        self.secure
    }

    fn stopped(&self) -> bool {
        self.forwarder.agent_stopped()
    }

    async fn popup_facts(&mut self) -> super::values::PopupFacts {
        let item = ax::Sendable(self.element.clone());
        let win_pid = self.window.pid;
        let mut facts = off(self.cx, move || {
            let elem_pid = ax::pid_of(item.get());
            super::values::PopupFacts {
                in_web_page: ax::in_web_area(item.get()),
                engine: elem_pid
                    .and_then(devtools::engine)
                    .or_else(|| devtools::engine(win_pid)),
                cocoa: elem_pid
                    .and_then(app::is_cocoa)
                    .or_else(|| app::is_cocoa(win_pid)),
                posts: true,
                shared: false,
                holds_menu: false,
            }
        })
        .await;
        // Only a select in a Chromium page reads these (`web_select`): a
        // native pop-up button gets no extra accessibility reads, as its
        // children or its app's focus, before its keys, which must keep
        // type-ahead's cadence.
        if facts.in_web_page == Some(true)
            && facts.engine == Some(agent_screen_model::devtools::Engine::Chromium)
        {
            // Whether keys typed into a select without the pipe reach the
            // agent's window only (#110).
            let (front, _) = shared_app::front(self.window, self.cx).await;
            let user_window =
                front == Front::FocusUnknown && shared_app::user_window(win_pid, self.cx).await;
            let item = ax::Sendable(self.element.clone());
            facts.posts = front.posts();
            facts.shared = front.shared(user_window);
            facts.holds_menu = off(self.cx, move || {
                crate::mac::shared_app::holds_menu(item.get())
            })
            .await;
        }
        facts
    }

    async fn choose_in_page(&mut self, title: &str, shown: &str) -> super::values::PageChoice {
        use super::values::PageChoice;
        use devtools::SelectChoice;
        let item = ax::Sendable(self.element.clone());
        let fallback = self.window;
        let title = title.to_owned();
        let shown = shown.to_owned();
        let forwarder = self.forwarder.clone();
        let within = self.bounds;
        off(self.cx, move || {
            let Some(target) = popup_window(item.get(), fallback) else {
                return PageChoice::Unpiped;
            };
            let (Some(bounds), Some(frame)) =
                (cg::window_bounds(target.window_id), ax::frame(item.get()))
            else {
                return PageChoice::Unpiped;
            };
            let at = frame.mid();
            if !within.contains(at) {
                return PageChoice::Unpiped;
            }
            match devtools::choose_option(target, bounds, at, &title, &shown, || {
                forwarder.agent_stopped()
            }) {
                SelectChoice::Unpiped => PageChoice::Unpiped,
                SelectChoice::NotSelect => PageChoice::NotSelect,
                SelectChoice::Elsewhere => PageChoice::Elsewhere,
                SelectChoice::Chosen => PageChoice::Chosen,
                SelectChoice::Already => PageChoice::Already,
                SelectChoice::Missing { shown, near } => PageChoice::Missing { shown, near },
                SelectChoice::Disabled => PageChoice::Disabled,
                SelectChoice::Unknown(why) => PageChoice::Unknown(why),
                SelectChoice::Stopped => PageChoice::Stopped,
            }
        })
        .await
    }

    async fn type_popup(&mut self, keys: &str) -> super::values::Typed {
        use super::values::Typed;
        use crate::mac::input::PopupTyped;
        let id = self.id;
        let fallback = self.window;
        let item = ax::Sendable(self.element.clone());
        let Some(target) = off(self.cx, move || popup_window(item.get(), fallback)).await else {
            return Typed::NotSent(ControlError::failed(
                "Accessibility names no window for the pop-up button, so nothing was typed. Refresh get_window_state and retry",
            ));
        };
        let typed = self
            .forwarder
            .choose_closed_popup(
                target,
                ax::Sendable(self.element.clone()),
                keys.to_owned(),
                self.bounds,
            )
            .await;
        match typed {
            PopupTyped::Typed => Typed::All,
            PopupTyped::Stopped(done) => Typed::Stopped(done),
            PopupTyped::Interrupted(done) => Typed::Interrupted(done),
            PopupTyped::Slow(done) => Typed::Slow(done),
            PopupTyped::Gone => Typed::NotSent(ControlError::failed(format!(
                "the pop-up button's window is no longer on display {id}, so nothing was typed. Call list_windows"
            ))),
            PopupTyped::Unfocused => Typed::NotSent(ControlError::failed(
                "the pop-up button didn't become its app's focused element, so keys could have gone to another control. Nothing was typed and no menu was opened. Refresh get_window_state and retry, or call request_help",
            )),
            PopupTyped::Spaced => Typed::NotSent(ControlError::invalid(
                "Agent Screen never types a space into a closed pop-up. Nothing was sent",
            )),
            PopupTyped::Busy => Typed::NotSent(
                app_busy(self.core, &self.forwarder, self.cx)
                    .await
                    .unwrap_or_else(|| ControlError::failed("nothing was typed; retry")),
            ),
            PopupTyped::Refused => {
                // Busy first: `take_refused` runs a forwarder job, which
                // clears it.
                if let Some(busy) = app_busy(self.core, &self.forwarder, self.cx).await {
                    return Typed::NotSent(busy);
                }
                let app = self
                    .forwarder
                    .take_refused()
                    .await
                    .map(|r| r.app)
                    .unwrap_or_else(|| "the app".into());
                Typed::NotSent(ControlError::failed(format!(
                    "{app}'s focused window is not on an Agent Display, so keys for the pop-up button could reach the user's window instead of yours on display {id}. Nothing was typed and no menu was opened. Click inside your window once and retry"
                )))
            }
        }
    }

    async fn set(&mut self, value: &str) -> super::values::Set {
        use super::values::Set;
        let item = ax::Sendable(self.element.clone());
        let value = value.to_owned();
        let forwarder = self.forwarder.clone();
        off(self.cx, move || {
            let stopped = || forwarder.agent_stopped();
            if stopped() {
                return Set::Stopped;
            }
            if !ax::settable(item.get(), "AXValue") {
                return Set::NotSettable;
            }
            match ax::set_attribute_result_if(
                item.get(),
                "AXValue",
                &objc2_core_foundation::CFString::from_str(&value),
                || !stopped(),
            ) {
                Some(ax::Action::Done) => Set::Sent,
                Some(ax::Action::NotTaken) => Set::Refused,
                Some(ax::Action::Unsure(_)) => Set::Uncertain,
                None if stopped() => Set::Stopped,
                None => Set::Refused,
            }
        })
        .await
    }

    async fn read(&mut self) -> Option<String> {
        let item = ax::Sendable(self.element.clone());
        off(self.cx, move || ax::string_attribute(item.get(), "AXValue")).await
    }

    async fn read_until(&mut self, deadline: Duration) -> ax::StringRead {
        if self.stopped() {
            return ax::StringRead::Unavailable;
        }
        let read_deadline = self.started + deadline;
        let Some(remaining) = read_deadline.checked_duration_since(Instant::now()) else {
            return ax::StringRead::Unavailable;
        };
        if remaining < ax::MIN_READ_TIMEOUT {
            return ax::StringRead::Unavailable;
        }
        let item = ax::Sendable(self.element.clone());
        let forwarder = self.forwarder.clone();
        let mut read = Box::pin(off(self.cx, move || {
            if forwarder.agent_stopped() {
                return ax::StringRead::Unavailable;
            }
            ax::try_string_attribute_until(item.get(), "AXValue", read_deadline)
        }));
        // Keep ONE AX read in flight up to the full remaining settle budget,
        // waking on a high-priority GCD timer every `READ_SLICE` to check
        // Takeover and the overall deadline without cancelling a >100 ms read.
        loop {
            if self.stopped() {
                return ax::StringRead::Unavailable;
            }
            let Some(left) = read_deadline.checked_duration_since(Instant::now()) else {
                return ax::StringRead::Unavailable;
            };
            let timer = gcd_timer(left.min(super::values::READ_SLICE));
            match futures::future::select(read.as_mut(), std::pin::pin!(timer)).await {
                futures::future::Either::Left((value, _)) => {
                    if self.stopped() || Instant::now() >= read_deadline {
                        return ax::StringRead::Unavailable;
                    }
                    return value;
                }
                futures::future::Either::Right((_, _)) => continue,
            }
        }
    }

    async fn confirm(&mut self) -> super::values::Confirm {
        use super::values::Confirm;
        let item = ax::Sendable(self.element.clone());
        let forwarder = self.forwarder.clone();
        off(self.cx, move || {
            if forwarder.agent_stopped() {
                return Confirm::Stopped;
            }
            if !ax::actions(item.get()).iter().any(|a| a == "AXConfirm") {
                return Confirm::Unsupported;
            }
            match ax::try_action_if(item.get(), "AXConfirm", || !forwarder.agent_stopped()) {
                Some(true) => Confirm::Done,
                Some(false) => Confirm::Refused,
                None if forwarder.agent_stopped() => Confirm::Stopped,
                None => Confirm::Refused,
            }
        })
        .await
    }

    async fn pause(&mut self, duration: Duration) {
        gcd_timer(duration).await;
    }
}

/// Schedule a timer on macOS's high-priority global GCD queue, independent of
/// GPUI's background executor queue.
async fn gcd_timer(delay: Duration) {
    use dispatch2::{
        DispatchQueue, DispatchQueueGlobalPriority, DispatchTime, GlobalQueueIdentifier,
    };
    let (tx, rx) = futures::channel::oneshot::channel::<()>();
    let when = DispatchTime::try_from(delay).unwrap_or(DispatchTime::NOW);
    let queue = DispatchQueue::global_queue(GlobalQueueIdentifier::Priority(
        DispatchQueueGlobalPriority::High,
    ));
    let _ = queue.after(when, move || {
        let _ = tx.send(());
    });
    let _ = rx.await;
}

/// Open an app in the background and place its new window on a display.
/// A URL with a scheme, or an existing file; `~/` means the home folder.
fn open_target(text: &str) -> Result<String, ControlError> {
    let text = text.trim();
    if let Some(rest) = text.strip_prefix("~/") {
        let home = std::env::var("HOME").unwrap_or_default();
        return open_target(&format!("{home}/{rest}"));
    }
    if text.starts_with('/') {
        return if std::path::Path::new(text).exists() {
            Ok(text.to_string())
        } else {
            Err(ControlError::not_found(format!("no file at {text}")))
        };
    }
    let scheme = text.split_once(':').map(|(s, _)| s);
    if scheme.is_some_and(|s| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
    }) {
        Ok(text.to_string())
    } else {
        Err(ControlError::invalid(
            "open takes a URL such as https://example.com or an absolute file path",
        ))
    }
}

/// Test builds may turn off the fallback for a browser that refuses the
/// agents' instance (ADR 0022), so a test beside the user's own browser
/// fails there, records nothing and never opens a window in theirs.
fn no_shared_fallback_for_tests() -> bool {
    cfg!(debug_assertions) && std::env::var("AGENTSCREEN_NO_SHARED_FALLBACK").as_deref() == Ok("1")
}

/// Test builds may hold the launch, so a test can start another copy of
/// the app while it waits (issue #35).
fn hold_launch_for_tests() {
    if cfg!(debug_assertions)
        && let Some(ms) = std::env::var("AGENTSCREEN_OPEN_DELAY_MS")
            .ok()
            .and_then(|v| v.parse().ok())
    {
        std::thread::sleep(Duration::from_millis(ms));
    }
}

/// `open -g`: without activating, like OpenConfiguration.activates = false.
async fn open_in_background(
    app: std::path::PathBuf,
    target: Option<String>,
    hidden: bool,
    start: &Start,
    cx: &mut AsyncApp,
) -> Option<std::sync::mpsc::Receiver<bool>> {
    let new_instance = start.new_instance();
    let arguments = start.open_arguments();
    let environment = start.environment.clone();
    cx.background_executor()
        .spawn(async move {
            hold_launch_for_tests();
            let mut open = std::process::Command::new("/usr/bin/open");
            open.arg("-g");
            if new_instance {
                open.arg("-n");
            }
            for (name, value) in &environment {
                open.arg("--env").arg(format!("{name}={value}"));
            }
            // A starting app draws its first window wherever macOS puts it,
            // on the user's screen; hidden, it draws nothing until moved.
            if hidden {
                open.arg("-j");
            }
            match target {
                Some(target) => open.arg("-a").arg(&app).arg(target),
                None => open.arg(&app),
            };
            open.arg("--args").args(&arguments);
            // `open` returns once the app has finished starting, a second
            // or more; the caller watches for the process meanwhile, and
            // hears whether `open` succeeded when it ends.
            let mut child = open.spawn().ok()?;
            let (done, outcome) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let ok = child.wait().is_ok_and(|s| s.success());
                if !ok {
                    log::warn!("open failed for {}", app.display());
                }
                let _ = done.send(ok);
            });
            Some(outcome)
        })
        .await
}

/// Wait, at most 10 s, until the browser window's page has loaded. A
/// window without a page, as another app's, returns at once.
async fn wait_for_page(target: WindowTarget, cx: &mut AsyncApp) {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(10) {
        let page = cx
            .background_executor()
            .spawn(async move { ax::page(target) })
            .await;
        let done = match page {
            ax::Page::Loading => false,
            ax::Page::NoWindow | ax::Page::Blank => started.elapsed() > Duration::from_secs(3),
            ax::Page::Loaded | ax::Page::Unknown => true,
        };
        if done {
            log::debug!(
                "launch: page {page:?} at {} ms",
                started.elapsed().as_millis()
            );
            return;
        }
        cx.background_executor()
            .timer(Duration::from_millis(100))
            .await;
    }
    log::info!("launch: page still loading after 10 s");
}

/// Wait until `target`, a running browser's new window made at
/// `created`, shows the page the agent's URL opened: that URL, or any
/// address after the one it showed first, as a redirect to https or www
/// shows. A browser sent a URL with `open` opens it in its key window:
/// until the new window has it, handing key focus back to the user's
/// window could make the browser open it there (#110). After 2 s from the
/// window's start, the URL has gone out and a slow page doesn't need the
/// user's focus: whether the page came by then. Blocks.
fn shows_url(target: WindowTarget, url: &str, created: Instant) -> bool {
    // What the window showed first, as a new tab page, before the URL.
    let mut first = None;
    while created.elapsed() < Duration::from_secs(2) {
        if let Some(shown) = ax::web_url(target) {
            let first = first.get_or_insert_with(|| shown.clone());
            if agent_screen_model::launch::same_page(url, &shown) || shown != *first {
                log::debug!(
                    "launch: the new window shows {shown:?} at {} ms",
                    created.elapsed().as_millis()
                );
                return true;
            }
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    log::info!("launch: the new window didn't show the agent's page within 2 s");
    false
}

/// The user's window of app `pid` that has its key focus, when it is off
/// the Agent Displays: the one a new window of the agent's takes it from.
fn user_key_window(pid: i32) -> Option<WindowTarget> {
    let id = ax::focused_window_id(pid)?;
    let window = windows::find(id)?;
    (!crate::mac::input::on_agent_display_at(window.bounds)).then_some(window.target)
}

/// Where app `pid`'s document windows are when none is on the user's
/// screen: each Agent Display that has one, labelled, with who has it, as
/// the session of display `id` sees them. Empty when one is on the user's
/// screen or it has none on screen.
async fn windows_away(
    core: &Entity<Core>,
    id: DisplayId,
    pid: i32,
    cx: &mut AsyncApp,
) -> Vec<(String, Holder)> {
    let holders = core.read_with(cx, |c, _| Holders::of(c, id));
    off(cx, move || {
        let windows: Vec<windows::Window> = windows::all()
            .into_iter()
            .filter(|w| w.target.pid == pid && w.layer == 0)
            .collect();
        if windows
            .iter()
            .any(|w| windows::display_role(w).accepts_window_request())
        {
            return Vec::new();
        }
        let mut away: Vec<(String, Holder)> = Vec::new();
        for w in &windows {
            let (holder, label) = holders.at_named(w.target.window_id, &w.bounds);
            let label = label.unwrap_or_else(|| "another display".into());
            if !away.iter().any(|(l, _)| *l == label) {
                away.push((label, holder));
            }
        }
        away
    })
    .await
}

/// The window of running app `pid` that another live Agent Session holds
/// on its display, as display `id`'s session reads it in `turns`.
async fn held_turn(
    core: &Entity<Core>,
    id: DisplayId,
    pid: i32,
    cx: &mut AsyncApp,
) -> Option<window_turn::Entry> {
    let holders: Vec<DisplayId> = core.read_with(cx, |c, _| {
        let probe = WindowTarget {
            pid: 0,
            window_id: 0,
        };
        c.displays
            .list
            .iter()
            .filter(|d| d.is_live())
            .filter(|d| c.displays.held_by(id, probe, Some(d.id)).is_some())
            .map(|d| d.id)
            .collect()
    });
    if holders.is_empty() {
        return None;
    }
    let found = off(cx, move || {
        holders
            .into_iter()
            .flat_map(|o| {
                windows::on_display(o)
                    .into_iter()
                    .filter(|w| w.target.pid == pid && w.layer == 0)
                    .map(move |w| (o, w))
            })
            .collect::<Vec<_>>()
    })
    .await;
    core.read_with(cx, |c, _| {
        let now_ms = c.elapsed_ms();
        found.into_iter().find_map(|(on, w)| {
            let held = c.displays.held_by_at(id, w.target, Some(on), now_ms)?;
            c.displays
                .turn_entry(&held, w.target.window_id, &w.app, now_ms)
        })
    })
}

/// What `launch_app` did.
struct Launched {
    window: Option<windows::Window>,
    was_running: bool,
    /// Why the launch returned this window or none. For an app Agent Screen started:
    /// `still_starting`, none yet; one it opens soon moves onto the display.
    /// For a running app: `existing_window`, the file shows in a window it
    /// had; `still_opening`, the file's window hasn't come yet;
    /// `just_started`, the user or another session started it moments ago
    /// and it isn't ready; `no_new_window`, its menus have no New Window;
    /// `app_busy`, that item is greyed out; `menus_unreadable`, its menus
    /// can't be read or used. With `display_window`, a running app that
    /// couldn't open a new window opened the URL in a window this display holds.
    reason: Option<&'static str>,
    /// The process, when this launch started it.
    pid: Option<i32>,
    /// The window opened in the user's own process of a browser that
    /// refuses the agents' instance (ADR 0022).
    shared: bool,
    /// The running app's window another live Agent Session holds, when
    /// the launch opened none for that reason.
    turns: Option<window_turn::Entry>,
    /// When the launch opened none and none of the running app's windows
    /// is on the user's screen: the Agent Displays its windows are on, with
    /// who has each, so the reply doesn't send the agent to the user's
    /// screen.
    windows_on: Vec<(String, Holder)>,
}

/// How long a cold start's windows count as the agent's, and the launch
/// watches for them (ADR 0007).
const LATE_WINDOW_WAIT: Duration = agent_screen_model::new_window::COLD_START;

/// How long a running app may take to make the window Agent Screen asked
/// for. A window it makes later may be the user's.
const ASKED_WINDOW_WAIT: Duration = Duration::from_millis(3000);

/// How long a launch waits, from asking, for a busy running app to say
/// what the window it just made is (#270).
const UNDESCRIBED_WAIT: Duration = Duration::from_secs(5);

/// How long after a launch gave up a busy app's window is still moved to
/// the display once the app describes it, as ADR 0007's watch waits.
const UNDESCRIBED_ADOPT: Duration = Duration::from_secs(60);

/// What accessibility says, now, of the window busy app `pid` made for a
/// launch but couldn't describe then (#270): `known` by the number the app
/// gave, or else its one new window not in `before`, as
/// `launch::undescribed_window` picks it. Blocking.
enum Undescribed {
    /// The app doesn't answer yet.
    Busy,
    /// No window is surely the one: gone, held by a display, or one of
    /// several new.
    Unsure,
    Window {
        id: u32,
        described: bool,
    },
}

fn find_undescribed(
    pid: i32,
    known: Option<u32>,
    before: &std::collections::HashSet<u32>,
) -> Undescribed {
    let Some(windows) = ax::windows_quick(pid) else {
        return Undescribed::Busy;
    };
    let listed: Vec<_> = windows
        .iter()
        .map(|w| agent_screen_model::launch::Listed {
            window: w.id,
            before: before.contains(&w.id),
            claimed: crate::mac::claims::display_of(w.id).is_some(),
            on_agent_display: w.frame.is_some_and(crate::mac::input::on_agent_display_at),
        })
        .collect();
    match agent_screen_model::launch::undescribed_window(known, &listed) {
        Some(id) => Undescribed::Window {
            id,
            described: windows.iter().any(|w| w.id == id && w.described),
        },
        None => Undescribed::Unsure,
    }
}

/// Whether the user pressed something in app `pid` since the launch asked
/// at `asked_at`, or acted towards it just now (ADR 0007): then a window
/// it made is left where it is, as it may be theirs.
fn user_acted_in(pid: i32, asked_at: Instant) -> bool {
    crate::mac::catch::user_acted_since(pid, asked_at)
        || crate::mac::catch::user_acted_recently(pid)
}

/// Move the window app `pid` made that it couldn't describe before the
/// launch gave up onto display `id` once the app says it is a window,
/// within `UNDESCRIBED_ADOPT`. `window` by its number, or else found on the
/// first tick the app answers while no launch of it runs, as the one new
/// window not in `before`, which holds all the app had when the launch
/// asked at `asked_at`, on screen or not. Not if the user has acted in the
/// app since, nor once it is gone or isn't surely the one: then it stays
/// where it is (ADR 0007). Once it is placed, `user_window` gets its key
/// focus back.
#[allow(clippy::too_many_arguments)]
fn adopt_undescribed(
    core: Entity<Core>,
    id: DisplayId,
    pid: i32,
    path: std::path::PathBuf,
    window: Option<u32>,
    before: std::collections::HashSet<u32>,
    asked_at: Instant,
    user_window: Option<WindowTarget>,
    cx: &mut AsyncApp,
) {
    cx.spawn(async move |cx: &mut AsyncApp| {
        let started = Instant::now();
        let mut window = window;
        while started.elapsed() < UNDESCRIBED_ADOPT {
            cx.background_executor()
                .timer(Duration::from_millis(250))
                .await;
            if user_acted_in(pid, asked_at) {
                log::info!(
                    "launch: the user acted in pid {pid} before its window {window:?} could be described; left where it is"
                );
                return;
            }
            // Another launch's window could pass for the new one.
            if window.is_none() && core.update(cx, |c, _| c.launching.contains(&path)) {
                continue;
            }
            let before = before.clone();
            let known = window;
            match off(cx, move || find_undescribed(pid, known, &before)).await {
                Undescribed::Busy => continue,
                Undescribed::Unsure => {
                    log::info!(
                        "launch: no window of pid {pid} is surely the one it made, {window:?}; left where it is"
                    );
                    return;
                }
                Undescribed::Window { id: found, described } => {
                    window = Some(found);
                    if !described {
                        continue;
                    }
                    // The look may have waited on the app.
                    if user_acted_in(pid, asked_at) {
                        log::info!(
                            "launch: the user acted in pid {pid} as its window {found} was described; left where it is"
                        );
                        return;
                    }
                    let target = WindowTarget {
                        pid,
                        window_id: found,
                    };
                    let placed = settle(&core, target, id, cx).await;
                    if placed.is_ok() {
                        // Placing it made it key; the user's window gets
                        // its key focus back.
                        // The agent's keys since the launch used up the
                        // note of it.
                        let forwarder = core.update(cx, |c, _| c.forwarder(id));
                        if let Some(user) = user_window {
                            forwarder.remember_window(user).await;
                        }
                        forwarder.keys_done().await;
                    }
                    log::info!(
                        "launch: window {found} of pid {pid}, described late, moved onto display {id}: {}",
                        placed.is_ok()
                    );
                    return;
                }
            }
        }
        log::info!(
            "launch: window {window:?} of pid {pid} still undescribed after {} s; left where it is",
            UNDESCRIBED_ADOPT.as_secs()
        );
    })
    .detach();
}
/// The same, counted from when `open` returns: it returns once the app has
/// the file.
const OPENED_WINDOW_WAIT: Duration = Duration::from_millis(2000);
/// However long `open` takes, a running app's turn ends this long after
/// Agent Screen's request.
const RUNNING_APP_TURN: Duration = Duration::from_millis(4000);

/// RUNNING_APP_TURN, or in test builds AGENTSCREEN_RUNNING_TURN_MS, which
/// sends every file down the path of one that opens late.
fn running_app_turn() -> Duration {
    std::env::var("AGENTSCREEN_RUNNING_TURN_MS")
        .ok()
        .filter(|_| super::debug::enabled())
        .and_then(|ms| ms.parse().ok())
        .map_or(RUNNING_APP_TURN, Duration::from_millis)
}

/// Arguments and environment for a new instance of an app.
#[derive(Clone, Default)]
struct Start {
    arguments: Vec<String>,
    environment: Vec<(String, String)>,
    /// The agents' instance of a browser the user runs, which takes the
    /// new window (ADR 0022).
    agents: Option<AgentsInstance>,
    /// This start is the agents' instance's (ADR 0022), shared by every
    /// session: no display holds it as an app it started.
    agents_start: bool,
    /// place_window's reopen of this one closed window of a running app
    /// (#413): no New Window press, and only this window answers.
    reopen_only: Option<u32>,
    /// place_window's reopen of a running app (#413): only this process
    /// answers, and one that quit is never started again in its place.
    reopen_pid: Option<i32>,
}

impl Start {
    fn parse(p: &Args) -> Result<Start, ControlError> {
        let arguments = match p.0.get("arguments") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(items)) => items
                .iter()
                .map(|v| {
                    v.as_str()
                        .map(String::from)
                        .ok_or_else(|| ControlError::invalid("arguments are strings"))
                })
                .collect::<Result<_, _>>()?,
            Some(_) => return Err(ControlError::invalid("arguments is a list of strings")),
        };
        let environment = match p.0.get("environment") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Object(map)) => map
                .iter()
                .map(|(k, v)| {
                    v.as_str()
                        .map(|v| (k.clone(), v.to_string()))
                        .ok_or_else(|| ControlError::invalid("environment values are strings"))
                })
                .collect::<Result<_, _>>()?,
            Some(_) => {
                return Err(ControlError::invalid(
                    "environment maps variable names to strings",
                ));
            }
        };
        if environment
            .iter()
            .any(|(k, _)| k.is_empty() || k.contains('='))
        {
            return Err(ControlError::invalid(
                "environment names are non-empty, without =",
            ));
        }
        Ok(Start {
            arguments,
            environment,
            agents: None,
            agents_start: false,
            reopen_only: None,
            reopen_pid: None,
        })
    }

    /// What `open` passes after `--args`. A document app that starts
    /// with nothing to open shows an Open panel, owned by a system service
    /// and left on the user's screen, instead of a window: ask for an
    /// untitled document. Only a starting app reads its arguments. Nor
    /// bring back windows from its last run, unsaved text included, which
    /// may be the user's. Given arguments, the app gets exactly those:
    /// Electron takes the first one that isn't a flag for its app folder.
    fn open_arguments(&self) -> Vec<String> {
        if self.arguments.is_empty() {
            [
                "-NSShowAppCentricOpenPanelInsteadOfUntitledFile",
                "NO",
                "-ApplePersistenceIgnoreState",
                "YES",
            ]
            .map(String::from)
            .to_vec()
        } else {
            self.arguments.clone()
        }
    }

    /// A running instance would ignore both: a new one starts.
    fn new_instance(&self) -> bool {
        !self.arguments.is_empty() || !self.environment.is_empty()
    }

    /// The same start with `switches` ahead of the agent's arguments.
    fn with_switches(&self, switches: Vec<String>) -> Start {
        Start {
            arguments: switches
                .into_iter()
                .chain(self.arguments.iter().cloned())
                .collect(),
            environment: self.environment.clone(),
            agents: None,
            agents_start: false,
            reopen_only: None,
            reopen_pid: None,
        }
    }
}

/// The agents' own instance of a Chromium browser (ADR 0022), running as
/// `pid` with Agent Screen's pipe.
#[derive(Clone)]
struct AgentsInstance {
    pid: i32,
}

/// How to start the browser at `path`: a Chromium browser the user already
/// runs gets the agents' instance (ADR 0022).
fn browser_plan(
    path: &std::path::Path,
    arguments: &[String],
) -> (
    agent_screen_model::agent_browser::Plan,
    Option<std::path::PathBuf>,
) {
    use agent_screen_model::agent_browser::{Plan, plan};
    let profile = (devtools::is_chromium(path) && app::handles_web(path))
        .then(|| app::agent_browser_profile(path))
        .flatten();
    let Some(profile) = profile else {
        return (Plan::AsAsked, None);
    };
    let running: Vec<(i32, Vec<String>)> = app::running_pids(path)
        .into_iter()
        .map(|pid| (pid, app::arguments(pid).unwrap_or_default()))
        .collect();
    let piped: Vec<i32> = running
        .iter()
        .map(|(pid, _)| *pid)
        .filter(|&pid| devtools::has_pipe(pid))
        .collect();
    let refused = refusal(path, &profile).is_some_and(|(_, known)| known);
    (
        plan(
            true,
            app::bundle_id_at(path)
                .is_some_and(|id| agent_screen_model::agent_browser::verified(&id)),
            arguments,
            &running,
            &piped,
            &profile,
            refused,
        ),
        Some(profile),
    )
}

/// The refusals file beside the agents' profile for the browser at `path`,
/// and whether it lists this version of the browser (ADR 0022).
fn refusal(
    path: &std::path::Path,
    profile: &std::path::Path,
) -> Option<(std::path::PathBuf, bool)> {
    use agent_screen_model::agent_browser::{REFUSALS, refuses};
    let file = profile.parent()?.join(REFUSALS);
    let record = std::fs::read_to_string(&file).unwrap_or_default();
    let known = refuses(
        &record,
        &app::bundle_id_at(path)?,
        &app::bundle_version_at(path).unwrap_or_default(),
    );
    Some((file, known))
}

/// Remember that the browser at `path` refused the agents' instance, so
/// later launches open in the user's process without trying again. The
/// profile folder goes to the Trash when this launch made it, since the
/// browser only wrote its first-run files there.
fn record_refusal(path: &std::path::Path, profile: &std::path::Path, made_profile: bool) {
    use agent_screen_model::agent_browser::with_refusal;
    if let (Some((file, _)), Some(id)) = (refusal(path, profile), app::bundle_id_at(path)) {
        let version = app::bundle_version_at(path).unwrap_or_default();
        let record = std::fs::read_to_string(&file).unwrap_or_default();
        if let Err(e) = std::fs::write(&file, with_refusal(&record, &id, &version)) {
            log::warn!("launch: couldn't record that {id} refuses a second instance: {e}");
        }
    }
    if made_profile && profile.exists() {
        match app::trash(profile) {
            Ok(()) => log::info!(
                "launch: moved the unused profile {} to the Trash",
                profile.display()
            ),
            Err(e) => log::warn!(
                "launch: couldn't move {} to the Trash: {e}",
                profile.display()
            ),
        }
    }
}

/// Ask the agents' instance for a new window on the display at `bounds`,
/// showing `url` if given, through its DevTools pipe, which opens it
/// without activating the browser. The page's target, and whether it went
/// into a window that was open already, as Dia puts it, which then is on
/// this display. A tab in a window elsewhere, such as another agent's
/// display, is closed, and so is the launch.
/// Where the page the agents' instance's pipe opened for a launch went.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PageWindow {
    /// A new window, which Chromium gives a frame.
    New,
    /// A tab in a window it had open on this display, with a frame.
    Open,
    /// None: the browser keeps its pages in windows Chromium gives no
    /// frame for, as Dia does. The page goes into the agents' window on this
    /// display through its address field.
    Frameless,
}

fn new_window_in(
    agents: &AgentsInstance,
    url: Option<&str>,
    bounds: crate::model::Rect,
) -> Result<(String, PageWindow), String> {
    use agent_screen_model::agent_browser::{TabLanding, tab_landing};
    let margin = agent_screen_model::launch::WINDOW_MARGIN;
    let channel = devtools::channel(agents.pid, Duration::from_secs(2)).ok_or_else(|| {
        format!(
            "(pid {}) doesn't answer on its pipe; call launch_app again",
            agents.pid
        )
    })?;
    match channel.new_window(url.unwrap_or("about:blank"), bounds.inset(margin, margin)) {
        Ok(devtools::NewPage::Window { target }) => Ok((target, PageWindow::New)),
        Ok(devtools::NewPage::Frameless) => Ok((String::new(), PageWindow::Frameless)),
        Ok(devtools::NewPage::Tab {
            target,
            bounds: window,
        }) => match tab_landing(window, bounds) {
            TabLanding::ThisDisplay => Ok((target, PageWindow::Open)),
            TabLanding::Elsewhere => {
                channel.close_target(&target);
                Err("opened the page as a tab in its window on another display, not in a new window, and the tab was closed; open the page in your window on this display with computer, or call launch_app again".into())
            }
        },
        Ok(devtools::NewPage::Unknown) => Err("didn't say where it opened the page".into()),
        Err(e) => Err(format!("made no window through its pipe: {e}")),
    }
}

/// The launch's window, fitted to display `id` through the agents'
/// instance's pipe when it reaches past the display.
async fn fit_agents_window(launched: Launched, id: DisplayId, cx: &AsyncApp) -> Launched {
    let Some(window) = launched.window.clone() else {
        return launched;
    };
    let display = cg::display_bounds(id);
    let size = (window.bounds.width, window.bounds.height);
    if !agent_screen_model::agent_browser::overflows(size, (display.width, display.height)) {
        return launched;
    }
    let (target, current) = (window.target, window.bounds);
    let margin = agent_screen_model::launch::WINDOW_MARGIN;
    let fitted = off(cx, move || {
        let set = devtools::channel(target.pid, Duration::from_secs(2))
            .is_some_and(|c| c.fit_window(current, display.inset(margin, margin)));
        log::info!(
            "launch: window {} of the agents' instance was {}x{}, past the display; fitted through its pipe: {set}",
            target.window_id,
            size.0,
            size.1
        );
        std::thread::sleep(Duration::from_millis(300));
        windows::on_display(id).into_iter().find(|w| w.target == target)
    })
    .await;
    Launched {
        window: fitted.or(Some(window)),
        ..launched
    }
}

/// Whether a process of the browser at `path` runs on a profile other than
/// the agents', as the user's does.
async fn users_run(path: &std::path::Path, profile: &std::path::Path, cx: &AsyncApp) -> bool {
    let (path, profile) = (path.to_path_buf(), profile.to_path_buf());
    off(cx, move || {
        app::running_pids(&path).into_iter().any(|pid| {
            !app::arguments(pid)
                .is_some_and(|argv| agent_screen_model::agent_browser::is_agents(&argv, &profile))
        })
    })
    .await
}

/// Whether a process of the browser at `path` runs on the agents' profile.
async fn agents_run(path: &std::path::Path, profile: &std::path::Path, cx: &AsyncApp) -> bool {
    let (path, profile) = (path.to_path_buf(), profile.to_path_buf());
    off(cx, move || {
        app::processes_of(&path).into_iter().any(|pid| {
            app::arguments(pid)
                .is_some_and(|argv| agent_screen_model::agent_browser::is_agents(&argv, &profile))
        })
    })
    .await
}

async fn launch(
    core: &Entity<Core>,
    id: DisplayId,
    name: &str,
    target: Option<&str>,
    start: &Start,
    cx: &mut AsyncApp,
) -> Result<Launched, ControlError> {
    let resolving = Instant::now();
    let asked = name.to_string();
    let path = off(cx, move || app::resolve(&asked)).await.ok_or_else(|| {
        ControlError::not_found(format!(
            "no app named {name}; give its bundle id, or the absolute path of its .app bundle if Launch Services doesn't list it, as for a build under /tmp"
        ))
    })?;
    // A plain file URL is its file, except for a browser, which opens it as
    // a page: then the URL route gives it a window of its own first. So
    // does a file path: a running browser opens one as a tab of its front
    // window, which may be the user's, and makes no window (#168).
    let browser = match target.filter(|t| t.starts_with("file://") || t.starts_with('/')) {
        Some(_) => {
            let path = path.clone();
            cx.background_executor()
                .spawn(async move { app::handles_web(&path) })
                .await
        }
        None => false,
    };
    let file = file_target(target, browser)?;
    let target = file.as_deref().or(target);
    log::debug!(
        "launch: {name} found in {} ms",
        resolving.elapsed().as_millis()
    );
    // Wait for another session's launch of the same app to finish.
    let mut free = false;
    for _ in 0..450 {
        free = core.update(cx, |c, _| c.launching.insert(path.clone()));
        if free {
            break;
        }
        cx.background_executor()
            .timer(Duration::from_millis(100))
            .await;
    }
    if !free {
        return Err(ControlError::failed(format!(
            "another session is still launching {name}; try again shortly"
        )));
    }
    // A catch kept on this app would race the launch's own for its window:
    // on every process of it, since the user's browser and the agents'
    // instance run from one bundle.
    let pids = off(cx, {
        let path = path.clone();
        move || app::processes_of(&path)
    })
    .await;
    let pause = |c: &mut Core, on: bool| {
        for (_, kept) in &c.kept_catches {
            if pids.contains(&kept.pid()) {
                kept.pause(on);
            }
        }
    };
    core.update(cx, |c, _| pause(c, true));
    // The idle quit never closes the agents' instance while this launch
    // may open a window in it; a quit that started ends first, so the plan
    // below finds the instance gone.
    let _hold = off(cx, {
        let path = path.clone();
        move || devtools::is_chromium(&path).then(devtools::hold_agents)
    })
    .await;
    // Decided while this launch holds the app, so two sessions don't both
    // start the agents' instance.
    // A reopen of one window goes to the process that has it, as asked.
    let (plan, profile) = if start.reopen_only.is_some() || start.reopen_pid.is_some() {
        (agent_screen_model::agent_browser::Plan::AsAsked, None)
    } else {
        off(cx, {
            let (path, arguments) = (path.clone(), start.arguments.clone());
            move || browser_plan(&path, &arguments)
        })
        .await
    };
    use agent_screen_model::agent_browser::{Plan, was_refused, without_debugging_port};
    // One left from an earlier run of Agent Screen has no pipe, the only
    // way to open its window without activating it: it quits, and a new one
    // starts.
    let plan = match (plan, profile.clone()) {
        (Plan::Replace(old), Some(profile)) => {
            log::info!("launch: the agents' {name} {old} has no pipe; quitting it to start anew");
            let gone = off(cx, move || {
                app::terminate(old);
                (0..50).any(|_| {
                    std::thread::sleep(Duration::from_millis(100));
                    (unsafe { libc::kill(old, 0) }) != 0
                })
            })
            .await;
            if !gone {
                core.update(cx, |c, _| {
                    pause(c, false);
                    c.launching.remove(&path);
                });
                return Err(ControlError::failed(format!(
                    "the agents' own {name} (pid {old}), left from an earlier run of Agent Screen, didn't quit within 5 s; ask the user to quit it, then call launch_app again"
                )));
            }
            Plan::Start(agent_screen_model::agent_browser::switches(&profile))
        }
        (plan, _) => plan,
    };
    let asked = start;
    let mut shared = plan == Plan::Shared;
    // Beside the user's own browser, a test never opens a window in it.
    if shared && no_shared_fallback_for_tests() {
        core.update(cx, |c, _| {
            pause(c, false);
            c.launching.remove(&path);
        });
        return Err(ControlError::failed(format!(
            "{name} would open in the user's own process, and the shared fallback is off for this test"
        )));
    }
    let starting = matches!(plan, Plan::Start(_));
    let made_profile = profile.as_ref().is_some_and(|p| !p.exists());
    let start = match (plan, profile.clone()) {
        (Plan::Start(switches), _) => {
            log::info!("launch: starting the agents' instance of {name}");
            let mut start = Start {
                arguments: without_debugging_port(&start.arguments),
                ..start.clone()
            }
            .with_switches(switches);
            start.agents_start = true;
            start
        }
        (Plan::Reuse(pid), Some(_)) => Start {
            agents: Some(AgentsInstance { pid }),
            ..start.clone()
        },
        _ => start.clone(),
    };
    let result = match &start.agents {
        Some(agents) if start.new_instance() => Err(ControlError::failed(format!(
            "the agents' own {name} already runs (pid {}), separate from the user's, and arguments and environment apply only when it starts. Call launch_app without them for a new window in it, or pass --user-data-dir with another folder for a separate instance",
            agents.pid
        ))),
        _ => launch_now(core, id, name, &path, target, &start, cx).await,
    };
    // A browser such as one that allows one instance quits at once on a
    // second start, whatever its profile, while the user's keeps running.
    // Only that is a refusal: a timeout or a crash is not remembered.
    let quit_at_once = matches!(&result, Ok(l) if l.reason == Some("already_running"));
    let refused = starting
        && was_refused(
            quit_at_once,
            match profile.as_deref() {
                Some(profile) => users_run(&path, profile, cx).await,
                None => false,
            },
        );
    let result = match profile.as_deref() {
        Some(_) if refused && no_shared_fallback_for_tests() => {
            log::info!(
                "launch: {name} refused the agents' instance; the fallback is off for this test"
            );
            Err(ControlError::failed(format!(
                "{name} quit at once beside the user's: it refused the agents' instance, and the shared fallback is off for this test"
            )))
        }
        Some(profile) if refused && !agents_run(&path, profile, cx).await => {
            log::info!(
                "launch: {name} refuses a second instance; opening the window in the user's"
            );
            off(cx, {
                let (path, profile) = (path.clone(), profile.to_path_buf());
                move || record_refusal(&path, &profile, made_profile)
            })
            .await;
            shared = true;
            launch_now(core, id, name, &path, target, asked, cx).await
        }
        _ => result,
    };
    let result = result.map(|l| Launched { shared, ..l });
    // The agents' instance's window, too big for the display, as Dia's
    // first one is: fit it through Chromium, which Dia follows.
    let agents_window = starting || start.agents.is_some();
    let result = match result {
        Ok(l) if agents_window && !shared => Ok(fit_agents_window(l, id, cx).await),
        other => other,
    };
    core.update(cx, |c, _| {
        pause(c, false);
        c.launching.remove(&path);
    });
    result
}

async fn start_key_hold(
    user: WindowTarget,
    cx: &mut AsyncApp,
) -> Option<crate::mac::key_hold::Hold> {
    off(cx, move || {
        crate::mac::input::is_front(user.pid)
            .then(|| crate::mac::key_hold::start(user))
            .flatten()
    })
    .await
}

async fn finish_key_hold(
    hold: &mut Option<crate::mac::key_hold::Hold>,
    end: agent_screen_model::key_hold::End,
    cx: &mut AsyncApp,
) {
    if let Some(id) = hold.take().map(|h| h.detach()) {
        off(cx, move || crate::mac::key_hold::finish(id, end)).await;
    }
}

async fn unclaim_and_already_running(
    core: &Entity<Core>,
    id: DisplayId,
    pid: i32,
    name: &str,
    instances_before: &[i32],
    cx: &mut AsyncApp,
) -> Result<Launched, ControlError> {
    core.update(cx, |c, _| {
        if let Some(d) = c.displays.get_mut(id) {
            d.started.remove(&pid);
        }
    });
    already_running(core, id, name, instances_before, cx).await
}

/// Start a Chromium or Electron app with a private DevTools pipe (ADR 0010,
/// ADR 0022). Returns the spawned pid, whether it starts with no window,
/// and a one-shot outcome channel on success; `None` falls back to
/// `open_in_background`.
async fn spawn_piped_browser(
    core: &Entity<Core>,
    name: &str,
    path: &std::path::Path,
    bounds: Rect,
    first: Option<&str>,
    start: &Start,
    cx: &mut AsyncApp,
) -> Option<(i32, bool, std::sync::mpsc::Receiver<bool>)> {
    let path = path.to_path_buf();
    // A browser opens its windows on the display, never on the user's
    // screen first (#123).
    let browser = off(cx, {
        let path = path.clone();
        move || app::handles_web(&path)
    })
    .await;
    // Started while a spare display is being made, it would lose
    // that place: let the spare come first, up to 2 s.
    for _ in 0..100 {
        if !browser || !core.read_with(cx, |c, _| c.making_spare()) {
            break;
        }
        cx.background_executor()
            .timer(Duration::from_millis(20))
            .await;
    }
    let mut arguments = if browser {
        agent_screen_model::launch::browser_window_switches(bounds)
    } else {
        Vec::new()
    };
    arguments.extend(start.open_arguments());
    // The agents' instance shows no window as it starts: Chromium shows
    // its startup window with activation, which takes the user's front
    // app. Its first window comes through the pipe, which opens windows
    // without activating it (ADR 0022). A browser that keeps its pages
    // in windows of its own, as Dia, opens its startup window without
    // activation and makes none through the pipe.
    let through_pipe = start.agents_start && {
        let path = path.clone();
        off(cx, move || {
            app::bundle_id_at(&path)
                .is_none_or(|id| agent_screen_model::agent_browser::pipe_makes_windows(&id))
        })
        .await
    };
    let first_page = if through_pipe {
        arguments.push(agent_screen_model::agent_browser::NO_STARTUP_WINDOW.into());
        Some(first.unwrap_or("about:blank").to_string())
    } else {
        arguments.extend(first.map(String::from));
        None
    };
    let environment = start.environment.clone();
    let started = off(cx, move || {
        hold_launch_for_tests();
        devtools::spawn(&path, &arguments, &environment)
    })
    .await;
    match started {
        Ok(pid) => {
            if start.agents_start
                && let Some(profile) = start
                    .arguments
                    .iter()
                    .find(|a| a.starts_with("--user-data-dir="))
            {
                devtools::mark_agents(pid, profile);
            }
            if let Some(url) = first_page {
                let margin = agent_screen_model::launch::WINDOW_MARGIN;
                let frame = bounds.inset(margin, margin);
                cx.background_executor()
                    .spawn(async move {
                        let made = devtools::channel(pid, Duration::from_secs(15))
                            .ok_or_else(|| "no pipe within 15 s".to_string())
                            .and_then(|c| {
                                // Its launch must be over before its first
                                // window shows, or Chromium brings that
                                // window to the front (#241).
                                app::finish_launch(pid);
                                c.new_window(&url, frame)
                            });
                        log::info!(
                            "launch: the agents' instance {pid}'s first window through its pipe: {made:?}"
                        );
                    })
                    .detach();
            }
            let (done, outcome) = std::sync::mpsc::channel();
            let _ = done.send(true);
            Some((pid, through_pipe, outcome))
        }
        Err(e) => {
            log::warn!("launch: couldn't start {name} with a pipe ({e}); opening it");
            None
        }
    }
}

enum RunningWindowStop {
    Failed(ControlError),
    Missing(&'static str),
}

/// The window this display holds that a running app's URL may open in,
/// when the app has no window outside the display's records (#309).
async fn held_url_window(
    core: &Entity<Core>,
    id: DisplayId,
    pid: i32,
    cx: &mut AsyncApp,
) -> Option<windows::Window> {
    let held = core.read_with(cx, |c, _| {
        c.displays
            .get(id)
            .map(|d| d.records.keys().copied().collect())
            .unwrap_or_default()
    });
    off(cx, move || {
        let app_windows: Vec<_> = cg::windows_of(pid)
            .into_iter()
            .filter(|w| w.layer == 0 && w.bounds.width > 40.0 && w.bounds.height > 40.0)
            .map(|w| w.target.window_id)
            .collect();
        if !agent_screen_model::launch::url_into_held_window(&app_windows, &held) {
            return None;
        }
        windows::on_display(id)
            .into_iter()
            .find(|w| w.target.pid == pid && w.layer == 0 && held.contains(&w.target.window_id))
    })
    .await
}

/// Ask a running app for a new window: through the agents' instance pipe
/// (ADR 0022), or through the app's New Window menu item with retries for an
/// app that just started.
#[allow(clippy::too_many_arguments)]
async fn request_running_window(
    core: &Entity<Core>,
    id: DisplayId,
    pid: i32,
    name: &str,
    bounds: Rect,
    target: Option<&str>,
    is_url: bool,
    agents: Option<&AgentsInstance>,
    catch_pause: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Option<(String, PageWindow)>, RunningWindowStop> {
    // An app that has just started may not have its menus yet.
    let mut asked = ax::NewWindow::NotReady;
    let mut pipe_page = None;
    // The agents' instance gets its window, and the URL in it, through
    // its pipe, never through its menus or LaunchServices (ADR 0022).
    if let Some(agents) = agents.cloned() {
        let url = target.filter(|_| is_url).map(String::from);
        let url_for_page = url.clone();
        let opened = {
            let agents = agents.clone();
            off(cx, move || new_window_in(&agents, url.as_deref(), bounds)).await
        };
        let failed = match opened {
            Ok((_, PageWindow::Frameless)) => {
                // Into the agents' window on this display, through the
                // page it shows.
                let (only, url) = (agents.pid, url_for_page.clone());
                let into = off(cx, move || {
                    let window = windows::on_display(id)
                        .into_iter()
                        .find(|w| w.target.pid == only && w.layer == 0)
                        .ok_or("keeps its pages in its own windows, which its pipe can't open, and has no window on this display; call launch_app again once its window is here".to_string())?;
                    if let Some(url) = url {
                        devtools::channel(only, Duration::from_secs(1))
                            .ok_or("doesn't answer on its pipe".to_string())?
                            .navigate_visible_page(bounds, &url)
                            .map_err(|e| format!("couldn't open the page in its window on this display: {e}"))?;
                    }
                    Ok::<_, String>(window.target.window_id)
                })
                .await;
                match into {
                    Ok(_) => {
                        asked = ax::NewWindow::Pressed;
                        pipe_page = Some((String::new(), PageWindow::Frameless));
                        None
                    }
                    Err(e) => Some(e),
                }
            }
            Ok(page) => {
                asked = ax::NewWindow::Pressed;
                pipe_page = Some(page);
                None
            }
            Err(e) => Some(e),
        };
        if let Some(e) = failed {
            return Err(RunningWindowStop::Failed(ControlError::failed(format!(
                "the agents' {name} {e}"
            ))));
        }
    }
    for _ in 0..10 {
        if agents.is_some() {
            break;
        }
        let pause = catch_pause.clone();
        asked = cx
            .background_executor()
            .spawn(async move {
                let asked = ax::press_new_window_with(pid, || {
                    if let Some(p) = pause.as_ref() {
                        p.store(false, std::sync::atomic::Ordering::Release);
                    }
                });
                if asked != ax::NewWindow::Pressed
                    && let Some(p) = pause.as_ref()
                {
                    p.store(true, std::sync::atomic::Ordering::Release);
                }
                asked
            })
            .await;
        if asked != ax::NewWindow::NotReady {
            break;
        }
        cx.background_executor()
            .timer(Duration::from_millis(150))
            .await;
    }
    // Just started and no window yet: its menus may not have the item
    // yet. Give them up to 3 s.
    let just_started = || {
        off(cx, move || {
            app::launched_within(pid, LATE_WINDOW_WAIT)
                && !windows::all()
                    .iter()
                    .any(|w| w.target.pid == pid && w.layer == 0)
        })
    };
    // Only this display's own launch has a watch that moves the window.
    let started_here = core.read_with(cx, |c, _| {
        c.displays.get(id).is_some_and(|d| d.started.contains(&pid))
    });
    // This display's own launch answers at once: its watch moves the
    // window when it comes.
    if asked == ax::NewWindow::Missing && !started_here && just_started().await {
        for _ in 0..20 {
            cx.background_executor()
                .timer(Duration::from_millis(150))
                .await;
            let pause = catch_pause.clone();
            asked = cx
                .background_executor()
                .spawn(async move {
                    let asked = ax::press_new_window_with(pid, || {
                        if let Some(p) = pause.as_ref() {
                            p.store(false, std::sync::atomic::Ordering::Release);
                        }
                    });
                    if asked != ax::NewWindow::Pressed
                        && let Some(p) = pause.as_ref()
                    {
                        p.store(true, std::sync::atomic::Ordering::Release);
                    }
                    asked
                })
                .await;
            if asked != ax::NewWindow::Missing {
                break;
            }
        }
    }
    let starting = asked == ax::NewWindow::Missing && just_started().await;
    let missing = match asked {
        ax::NewWindow::Pressed => None,
        ax::NewWindow::Disabled => Some("app_busy"),
        // The first launch's watch moves its window when it comes.
        ax::NewWindow::Missing if started_here && starting => Some("still_starting"),
        // Started by the user or another session moments ago.
        ax::NewWindow::Missing if starting => Some("just_started"),
        ax::NewWindow::Missing => Some("no_new_window"),
        ax::NewWindow::NotReady => Some("menus_unreadable"),
    };
    // A locked screen or a stuck lock-screen shield hides every window and
    // menu from Accessibility, which reads as a busy or starting app (#423).
    if missing.is_some()
        && let Some(why) = off(cx, ax::lock_shield_error_message).await
    {
        return Err(RunningWindowStop::Failed(ControlError::failed(format!(
            "could not open a new window of {name}: {why}"
        ))));
    }
    match missing {
        Some(reason) => Err(RunningWindowStop::Missing(reason)),
        None => Ok(pipe_page),
    }
}

/// Note that display `id` is launching the running app `pid`, before the
/// window the launch opens, a new one or a document's, shows on the
/// user's screen: another display's catch or cold-start watch that sees it
/// there leaves it to this launch (`new_window::another_may_have_made`).
/// The mark holds until the launch, with its watch for a late document,
/// ends and drops the guard, at most `new_window::LAUNCH_MARK_MAX` from
/// the launch call or the watch's start.
fn note_launching(id: DisplayId, pid: i32) -> crate::mac::catch::Launching {
    crate::mac::catch::launching(id, pid)
}

/// Send a URL to a running app's newly opened window before placing it,
/// trying its address field first and falling back to `open_in_background`.
async fn open_url_in_new_window(
    new_window: WindowTarget,
    path: &std::path::Path,
    target: Option<&str>,
    was_running: bool,
    is_url: bool,
    uses_agents_instance: bool,
    cx: &mut AsyncApp,
) -> Option<bool> {
    match (was_running && is_url && !uses_agents_instance)
        .then_some(target)
        .flatten()
    {
        // The agents' instance opened the URL in the window itself.
        None if uses_agents_instance && is_url => Some(true),
        Some(target) => {
            // Into the new window's address field where there is
            // one Agent Screen knows; else the system sends the URL.
            let url = target.to_string();
            let in_field = cx
                .background_executor()
                .spawn(async move { ax::open_in_address_field(new_window, &url) })
                .await;
            log::debug!("launch: URL through the address field: {in_field}");
            Some(
                in_field
                    || match open_in_background(
                        path.to_path_buf(),
                        Some(target.to_string()),
                        false,
                        &Start::default(),
                        cx,
                    )
                    .await
                    {
                        Some(outcome) => {
                            cx.background_executor()
                                .spawn(async move {
                                    outcome
                                        .recv_timeout(Duration::from_secs(10))
                                        .unwrap_or(false)
                                })
                                .await
                        }
                        None => false,
                    },
            )
        }
        None => None,
    }
}

/// Watch for the URL to show in `window`, then hand key focus back to the
/// user's window and release any held keys (#110).
fn spawn_url_handback(
    window: WindowTarget,
    url: String,
    detected: Instant,
    hold: Option<crate::mac::key_hold::Hold>,
    user_window: Option<WindowTarget>,
    cx: &mut AsyncApp,
) -> gpui::Task<bool> {
    let held = hold.map(|h| h.detach());
    cx.background_executor().spawn(async move {
        let shown = shows_url(window, &url, detected);
        // The hold makes the user's window key, then sends
        // on what it held. Without one going on, focus goes
        // back here.
        let ran = held.is_some_and(|id| {
            crate::mac::key_hold::finish(id, agent_screen_model::key_hold::End::HandedBack)
        });
        if !ran
            && let Some(user) = user_window
            && crate::mac::input::is_front(user.pid)
            && ax::focused_window_id(user.pid) == Some(window.window_id)
        {
            let given = ax::make_main(user);
            log::debug!("launch: key focus back to the user's window: {given}");
        }
        shown
    })
}

/// Check whether `document` is already shown in a pre-existing window; if not,
/// watch for a late window showing it so it does not stay on the user's screen.
/// `launching`, the launch's mark (`note_launching`), lasts as long as the
/// watch, up to 30 s from the watch's start.
/// Returns `(shown_already, watching_started)`.
#[allow(clippy::too_many_arguments)]
async fn watch_late_document(
    core: &Entity<Core>,
    id: DisplayId,
    pid: i32,
    before: &std::collections::HashSet<u32>,
    document: Option<std::path::PathBuf>,
    document_catch: Option<crate::mac::catch::Catch>,
    launching: Option<crate::mac::catch::Launching>,
    cx: &mut AsyncApp,
) -> (bool, bool) {
    let shown_already = match document.clone() {
        Some(d) => {
            let before = before.clone();
            cx.background_executor()
                .spawn(async move {
                    windows::all().iter().any(|w| {
                        w.target.pid == pid
                            && before.contains(&w.target.window_id)
                            && shows_document(w.target, &d)
                    })
                })
                .await
        }
        None => false,
    };
    let watching = document
        .filter(|_| !shown_already)
        .filter(|d| core.update(cx, |c, _| c.watching.insert((pid, d.clone()))));
    let Some(document) = watching else {
        return (shown_already, false);
    };
    // A catch for the file's window moves it as it appears; the poll
    // covers an app that names the document only after.
    let core = core.clone();
    let before = before.clone();
    cx.spawn(async move |cx: &mut AsyncApp| {
        // The mark counts from here, past the launch call's own wait, and
        // the watch ends with it.
        let marked_until = launching.as_ref().and_then(|l| l.renew());
        for _ in 0..200 {
            cx.background_executor()
                .timer(Duration::from_millis(150))
                .await;
            if marked_until.is_some_and(|until| Instant::now() >= until) {
                break;
            }
            let taken = document_catch.as_ref().and_then(|c| c.taken());
            let (seen, file) = (before.clone(), document.clone());
            let late = cx
                .background_executor()
                .spawn(async move {
                    windows::all().into_iter().find(|w| {
                        w.target.pid == pid
                            && w.layer == 0
                            && !seen.contains(&w.target.window_id)
                            && (taken == Some(w.target.window_id)
                                || shows_document(w.target, &file))
                    })
                })
                .await;
            if let Some(late) = late {
                let _ = settle(&core, late.target, id, cx).await;
                break;
            }
            if !takes_windows(&core, id, cx) {
                break;
            }
        }
        drop(document_catch);
        drop(launching);
        core.update(cx, |c, _| c.watching.remove(&(pid, document)));
    })
    .detach();
    (shown_already, true)
}

async fn launch_now(
    core: &Entity<Core>,
    id: DisplayId,
    name: &str,
    path: &std::path::Path,
    target: Option<&str>,
    start: &Start,
    cx: &mut AsyncApp,
) -> Result<Launched, ControlError> {
    let path = path.to_path_buf();
    let agents = start.agents.clone();
    let started = Instant::now();
    // Windows already on screen, or claimed by any display, aren't new.
    let mut before: std::collections::HashSet<u32> = off(cx, || {
        cg::on_screen_ids_where(|_, layer, bounds| {
            (0..=8).contains(&layer) && bounds.width > 40.0 && bounds.height > 40.0
        })
        .into_iter()
        .collect()
    })
    .await;
    before.extend(core.read_with(cx, |c, _| {
        c.displays
            .list
            .iter()
            .flat_map(|d| d.records.keys().copied())
            .collect::<Vec<_>>()
    }));
    // Every window then, minimized, hidden and on other Spaces too, as the
    // app's own list names them: a busy app's undescribed window is a new
    // one (#270), never the user's minimized one.
    let mut all_before = off(cx, cg::all_ids).await;
    all_before.extend(before.iter().copied());
    // A new instance is a starting app, whatever else runs from the bundle.
    let fresh = start.new_instance();
    // The agents' instance of a browser the user runs is the only one this
    // launch may use (ADR 0022).
    // place_window's reopen goes to the one process it found, never another
    // instance of the bundle.
    let only = agents.as_ref().map(|a| a.pid).or(start.reopen_pid);
    let process_watch =
        std::sync::Arc::new(std::sync::Mutex::new(app::ProcessWatch::new(&path, only)));
    let poll_pids = {
        let watch = std::sync::Arc::clone(&process_watch);
        move || {
            watch
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .poll_running_pids()
        }
    };
    let instances_before = off(cx, poll_pids.clone()).await;
    let was_running = !fresh && !instances_before.is_empty();
    // The process place_window would reopen quit meanwhile: starting the
    // app again would be a cold start nobody asked for.
    if start.reopen_pid.is_some() && !was_running {
        log::info!(
            "launch: pid {:?} to reopen is gone; not starting it again",
            start.reopen_pid
        );
        return Ok(Launched {
            window: None,
            was_running: false,
            reason: Some("reopen_failed"),
            pid: None,
            shared: false,
            turns: None,
            windows_on: Vec::new(),
        });
    }
    // New windows go straight onto the display, before the user sees them
    // or AeroSpace files them in the user's workspace.
    let bounds = cg::display_bounds(id);
    let screen = MainThreadMarker::new().and_then(|mtm| app::screen_name(id, mtm));
    // A starting app opens the URL or file in its first window. A running
    // one opens a file in a window of its own, but a URL as a tab of its
    // front window, which may be the user's. Ask for a new window first.
    // If it can't open one, send the URL only when this display holds
    // all of the app's windows.
    let is_url = target.is_some_and(|t| !t.starts_with('/'));
    // A running app opens no window on launch; ask it for a new one through
    // the menu item that opens one. Without such an item, as in Calculator
    // or Notes, there is none to give: say so now.
    let asked_for_window = was_running && (target.is_none() || is_url);
    // A running app may be the user's: take only the window Agent Screen
    // opens, and stay paused until `request_running_window` confirms an
    // enabled New Window menu item so an unrelated user window opened during
    // menu inspection is never grabbed (#413). A starting app's windows are
    // all Agent Screen's.
    let limit = was_running.then_some(1);
    let start_paused = asked_for_window && agents.is_none();
    let catch_from = |pid: i32| {
        let screen = screen.clone();
        async move {
            if start_paused {
                crate::mac::catch::Catch::start_paused(pid, id, screen, limit).await
            } else {
                crate::mac::catch::Catch::start(pid, id, screen, limit).await
            }
        }
    };
    let running = instances_before.first().copied();
    // The agents' running instance is shared by every session: its window
    // is the one its pipe made for this page, found below, and a catch
    // could take another session's window first.
    let mut catch = match running.filter(|_| !fresh && agents.is_none()) {
        Some(pid) => catch_from(pid).await,
        None => None,
    };

    // A running app given a file: its window is the one that shows the
    // file, whenever it comes, and never one the user opens meanwhile.
    let document = target
        .filter(|t| was_running && t.starts_with('/'))
        .and_then(|t| std::fs::canonicalize(t).ok());
    let first = (!was_running || !is_url)
        .then(|| target.map(String::from))
        .flatten();
    // Opening a running app with nothing to open only reopens it, and
    // TextEdit and others answer a reopen with a window of their own, on
    // the user's screen, besides the one Command-N asks for below.
    let could_not_open = || ControlError::failed(format!("could not open {name}"));
    let requested_at = Instant::now();
    // The new window may take the app's key focus from the user's window
    // before Agent Screen sees it: note theirs now, to hand it back after.
    let mut user_window = None;
    // A running app asked for a window may activate itself as it shows it,
    // as Finder does: the user's front app gets the front back while the
    // launch runs and a moment after (`mac::launch_front`).
    let _front_guard = running
        .filter(|_| !fresh)
        .map(crate::mac::launch_front::guard);
    if let Some(pid) = running.filter(|_| !fresh) {
        core.update(cx, |c, _| c.forwarder(id))
            .remember_user_window(pid)
            .await;
        user_window = off(cx, move || user_key_window(pid)).await;
    }
    // A Chromium or Electron app that starts here gets a private DevTools
    // pipe, so drags in its pages work (ADR 0010). `open` can't hand it
    // one: Agent Screen starts it. Only a browser takes a URL or file as
    // an argument; another app given one starts through `open`, without.
    let piped = !was_running
        && off(cx, {
            let (path, given) = (path.clone(), first.is_some());
            move || devtools::is_chromium(&path) && (!given || app::handles_web(&path))
        })
        .await;
    let mut spawned = None;
    // The agents' instance starts with no window, and its first comes
    // through its pipe at the display's frame (ADR 0022).
    let mut windowless = false;
    let opening = if piped {
        spawn_piped_browser(core, name, &path, bounds, first.as_deref(), start, cx)
            .await
            .map(|(pid, through_pipe, outcome)| {
                spawned = Some(pid);
                windowless = through_pipe;
                outcome
            })
    } else {
        None
    };
    // The running app's document window opens on the user's screen too.
    // The mark lasts until this launch returns.
    let mut launching = running
        .filter(|_| !fresh && document.is_some())
        .map(|pid| note_launching(id, pid));
    let opening = match opening {
        Some(o) => Some(o),
        None if !was_running || first.is_some() => Some(
            open_in_background(path.clone(), first, !was_running, start, cx)
                .await
                .ok_or_else(could_not_open)?,
        ),
        None => None,
    };
    // How `open` ended: None while it runs, or without one.
    let mut opened: Option<(bool, Instant)> = None;
    let poll_open = |opened: &mut Option<(bool, Instant)>| {
        if opened.is_none()
            && let Some(Ok(ok)) = opening.as_ref().map(|o| o.try_recv())
        {
            *opened = Some((ok, Instant::now()));
        }
        matches!(opened, Some((false, _)))
    };
    let mut pid = None;
    // A new process of the bundle may be another tool's, started from a
    // shell meanwhile (issue #35): the new instance is the one launchd
    // started with these arguments. One that restarted itself under
    // another pid matches neither, so the first new one is it after all.
    let asked = start.open_arguments();
    let mut other = None;
    // A new instance of an app that already runs may be one that allows
    // only one: it hands its launch to the running instance and quits.
    let single_instance_risk = fresh && !instances_before.is_empty();
    let quit = |pid: i32| {
        let path = path.clone();
        move || {
            let here = spawned == Some(pid);
            let alive =
                !here && only.is_none_or(|o| o == pid) && app::is_bundle_pid_running(pid, &path);
            agent_screen_model::launch::has_quit(
                here,
                here && unsafe { libc::kill(pid, 0) } == 0,
                alive,
            )
        }
    };
    for _ in 0..200 {
        // Started here: its pid is known.
        if spawned.is_some() {
            pid = spawned;
            break;
        }
        let now = off(cx, poll_pids.clone()).await;
        pid = if fresh {
            let new: Vec<i32> = now
                .into_iter()
                .filter(|p| !instances_before.contains(p))
                .collect();
            other = other.or(new.first().copied());
            let asked = asked.clone();
            off(cx, move || {
                new.into_iter().find(|&p| {
                    let parent = app::parent_pid(p).unwrap_or(0);
                    let argv = app::arguments(p).unwrap_or_default();
                    agent_screen_model::launch::is_opened(parent, &argv, &asked)
                })
            })
            .await
        } else {
            now.into_iter().next()
        };
        if pid.is_some() {
            break;
        }
        if poll_open(&mut opened) {
            return Err(could_not_open());
        }
        // `open` came back and no new process runs: an app that allows one
        // instance passed the launch to the running one and quit (#29).
        if single_instance_risk
            && other.is_none()
            && matches!(opened, Some((true, at)) if at.elapsed() > Duration::from_millis(500))
        {
            return already_running(core, id, name, &instances_before, cx).await;
        }
        cx.background_executor()
            .timer(Duration::from_millis(20))
            .await;
    }
    if pid.is_none() && other.is_some() {
        log::info!("launch: no new instance of {name} matched its launch; taking {other:?}");
    }
    let Some(pid) = pid.or(other) else {
        // Name a locked screen or a stuck lock-screen shield, which can
        // keep the launch from finishing (#423).
        return Err(ControlError::failed(
            match off(cx, ax::lock_shield_error_message).await {
                Some(why) => format!("{name} did not start: {why}"),
                None => format!("{name} did not start"),
            },
        ));
    };
    if single_instance_risk && off(cx, quit(pid)).await {
        return already_running(core, id, name, &instances_before, cx).await;
    }
    // Two sessions launching an app at once both see it start; it's the
    // first one's. Its cold start counts from here.
    let launched_at = Instant::now();
    if !was_running {
        // The agents' instance is every session's: no display holds it,
        // keeps a catch on it, or hands it to the session's next display.
        let ours = start.agents_start
            || core.update(cx, |c, _| {
                let claimed = c.displays.list.iter().any(|d| d.started.contains(&pid));
                !claimed
                    && c.displays
                        .get_mut(id)
                        .is_some_and(|d| d.started.insert(pid))
            });
        // Its windows are the agent's for 30 s from now unless the user
        // acts on it, whenever launch_app answers.
        if ours {
            crate::mac::catch::agent_acted_for(id, pid, LATE_WINDOW_WAIT);
        }
    }
    // A starting app takes accessibility observers only once it has set
    // up; until then, try again, and move any window that beats it.
    for _ in 0..100 {
        if catch.is_some() || single_instance_risk && off(cx, quit(pid)).await {
            break;
        }
        catch = catch_from(pid).await;
        let seen = before.clone();
        // `open -j` starts an app hidden; one Agent Screen started itself
        // is hidden as soon as it can be, so its first window doesn't
        // draw on the user's screen.
        let hide = spawned.is_some() && !windowless;
        cx.background_executor()
            .spawn(async move {
                if hide && !app::is_hidden(pid) {
                    app::hide(pid);
                }
                // Never grab an arbitrary on-screen window of an already-running
                // app before `request_running_window` asks it for a new window (#413).
                if !asked_for_window {
                    for window_id in cg::on_screen_ids_where(|p, layer, bounds| {
                        p == pid && layer == 0 && bounds.width > 40.0 && bounds.height > 40.0
                    }) {
                        if !seen.contains(&window_id) {
                            let _ = ax::move_into(WindowTarget { pid, window_id }, bounds);
                        }
                    }
                }
            })
            .await;
        if catch.is_none() {
            cx.background_executor()
                .timer(Duration::from_millis(20))
                .await;
        }
    }
    log::debug!(
        "launch: {name} is pid {pid} at {} ms, catching new windows: {}",
        started.elapsed().as_millis(),
        catch.is_some()
    );
    if single_instance_risk && off(cx, quit(pid)).await {
        return unclaim_and_already_running(core, id, pid, name, &instances_before, cx).await;
    }
    // Started hidden: once its windows sit on the display, show them there.
    if !was_running && !windowless {
        for _ in 0..150 {
            // Browsers show themselves as they start, which draws their
            // first window on the user's screen: hide them again until it
            // sits on the display.
            let moved = off(cx, move || {
                if !app::is_hidden(pid) {
                    app::hide(pid);
                }
                ax::move_all_into(pid, bounds)
            })
            .await;
            if moved > 0 {
                break;
            }
            cx.background_executor()
                .timer(Duration::from_millis(20))
                .await;
        }
        off(cx, move || app::unhide(pid)).await;
    }

    // From the New Window press until its window is caught and placed, the
    // app is this display's turn (ADR 0030): another session's keys or
    // click can't make its own window key in between. Taken before the
    // user's keys are held, so they are never held during the wait.
    let mut launch_turn = None;
    if asked_for_window {
        launch_turn = match app_turn(core, id, pid, What::Launch, cx).await {
            Ok(turn) => Some(turn),
            Err(busy) => {
                drop(catch);
                return Err(busy);
            }
        };
    }
    // The new window takes the app's key focus from the user's window, in
    // their front app, until Agent Screen hands it back: hold their keys
    // meanwhile and send them on to their window after (#110).
    let mut hold = match user_window {
        Some(user) if asked_for_window => start_key_hold(user, cx).await,
        _ => None,
    };
    // The page the agents' instance's pipe opened for this launch, and
    // whether it went into a window on the display that was open already.
    let mut pipe_page: Option<(String, PageWindow)> = None;
    let mut reopen_watch: Option<ReopenWatchGuard> = None;
    let mut reopen_cascade: Option<ReopenCascade> = None;
    let mut closed_reopenable: std::collections::HashSet<u32> = std::collections::HashSet::new();
    // Records of the closed windows a reopen may show again, by display:
    // left as they are until the reopened window is claimed (#413).
    let mut stale_reopen: Vec<(DisplayId, u32)> = Vec::new();
    // Why a windowless app wasn't reopened, when it needed the user's word
    // or the window asked for can't come back that way.
    let mut reopen_refusal: Option<&'static str> = None;
    if asked_for_window {
        launching = Some(note_launching(id, pid));
        let catch_pause = catch.as_ref().map(|c| c.pause_handle());
        // place_window's reopen of one window never presses New Window,
        // which would make another window than the one asked for (#413).
        let requested = if start.reopen_only.is_some() && target.is_none() && agents.is_none() {
            Err(RunningWindowStop::Missing("no_new_window"))
        } else {
            request_running_window(
                core,
                id,
                pid,
                name,
                bounds,
                target,
                is_url,
                agents.as_ref(),
                catch_pause,
                cx,
            )
            .await
        };
        match requested {
            Ok(page) => pipe_page = page,
            Err(stop) => {
                // No window will take the user's focus: what was held goes to
                // their window, which still has it.
                finish_key_hold(&mut hold, agent_screen_model::key_hold::End::NoWindow, cx).await;
                let mut handled_reopen = false;
                if let RunningWindowStop::Missing(reason) = stop
                    && target.is_none()
                    && agents.is_none()
                    && agent_screen_model::launch::REOPEN_REASONS.contains(&reason)
                {
                    // Disarm and await full observer + AeroSpace-follower
                    // teardown BEFORE probing eligibility and BEFORE any
                    // reopen step, so nothing from `catch` can move a window
                    // before or after teardown (#413).
                    let caught_already = catch.as_ref().and_then(|c| c.taken()).is_some();
                    if let Some(active_catch) = catch.take() {
                        active_catch.stop().await;
                    }
                    if !caught_already {
                        let (windowless, fresh_on_screen, fresh_all_ids) =
                            off(cx, move || probe_windowless(pid)).await;
                        log::info!("launch: {name} has no new window ({reason}); {windowless:?}");
                        let reopen_only = start.reopen_only;
                        let bundle = off(cx, move || app::bundle_id(pid)).await;
                        // A Protected App's window comes only with the
                        // user's word, unless No restrictions is on.
                        let protected = core
                            .read_with(cx, |c, _| c.autonomy.protected(bundle.as_deref()))
                            && !crate::autonomy::unrestricted();
                        let mut needs_consent = false;
                        // A window of it put away where the user can't see
                        // it, minimized, hidden or on another Space, comes
                        // onto the display itself, with no Window Request
                        // (ADR 0007). place_window's reopen of one window
                        // brings only that one.
                        let recover: Vec<u32> = windowless
                            .recover
                            .iter()
                            .copied()
                            .filter(|&w| reopen_only.is_none_or(|only| only == w))
                            .collect();
                        if !windowless.open && !recover.is_empty() {
                            let initial = core.read_with(cx, |c, _| {
                                c.displays.get(id).map(|d| (d.kind, d.lifetime))
                            });
                            let bundle = bundle.clone();
                            let candidates: Vec<(windows::Window, Option<String>)> =
                                off(cx, move || {
                                    recover
                                        .iter()
                                        .filter_map(|&w| windows::find_any(w))
                                        .filter(|w| w.target.pid == pid)
                                        .map(|w| (w, bundle.clone()))
                                        .collect()
                                })
                                .await;
                            match recover_onto(core, id, initial, &candidates, cx).await? {
                                Recovery::Placed(_, target) => {
                                    let placed = off(cx, move || windows::find(target.window_id))
                                        .await
                                        .filter(|w| w.target == target);
                                    if let Some(window) = placed {
                                        log::info!(
                                            "launch: {name}'s window {} was off the user's screen; brought it onto display {id}",
                                            target.window_id
                                        );
                                        return Ok(Launched {
                                            window: Some(window),
                                            was_running: true,
                                            reason: Some("recovered"),
                                            pid: None,
                                            shared: false,
                                            turns: None,
                                            windows_on: Vec::new(),
                                        });
                                    }
                                }
                                Recovery::NeedsConsent(..) => {
                                    log::info!(
                                        "launch: {name}'s put-away window needs the user's word (Protected App, Kept Window, taken back or on their screen now)"
                                    );
                                    needs_consent = true;
                                }
                                Recovery::Failed(err) => {
                                    log::info!(
                                        "launch: {name}'s put-away windows didn't come onto the display: {err:?}"
                                    );
                                }
                            }
                        }
                        // Display records, read only: a live display's record
                        // of a window on screen, or a hand-over in flight,
                        // stops the reopen. Any other record of a window the
                        // reopen may show again is stale (WeChat never
                        // destroys its closed main window): it stays as it is
                        // until the reopened window is claimed, which carries
                        // its Origin and Home over. A Kept Window or one the
                        // user took back that the reopen would show again
                        // needs the user's word.
                        let reshow = windowless.reshow.clone();
                        let on_screen_now: std::collections::HashSet<u32> =
                            fresh_on_screen.iter().copied().collect();
                        let (still_live, vetoed, users, recorded_after, stale) =
                            core.read_with(cx, |c, _| {
                                let live = c.displays.get(id).is_some_and(|d| d.is_live());
                                let mut vetoed = false;
                                let mut stale = Vec::new();
                                for d in &c.displays.list {
                                    for r in d.records.values().filter(|r| r.target.pid == pid) {
                                        let wid = r.target.window_id;
                                        if agent_screen_model::launch::record_vetoes_reopen(
                                            d.is_live(),
                                            on_screen_now.contains(&wid),
                                        ) || d.is_handing_over(wid)
                                        {
                                            vetoed = true;
                                        } else if reshow.contains(&wid) {
                                            stale.push((d.id, wid));
                                        }
                                    }
                                }
                                let users = reshow.iter().any(|&w| {
                                    c.autonomy.kept.contains(w)
                                        || c.displays.list.iter().any(|d| d.returned.contains(&w))
                                        || windows::is_users(w)
                                });
                                let recorded_after: std::collections::HashSet<u32> = c
                                    .displays
                                    .list
                                    .iter()
                                    .flat_map(|d| d.records.keys().copied())
                                    .collect();
                                (live, vetoed, users, recorded_after, stale)
                            });
                        let stale_wids: std::collections::HashSet<u32> =
                            stale.iter().map(|&(_, w)| w).collect();
                        // place_window's reopen answers only for the window it
                        // asked for: one the reopen may show again.
                        let only_reshown = reopen_only.is_none_or(|w| reshow.contains(&w));
                        let may_reopen = windowless.may_reopen
                            && !vetoed
                            && still_live
                            && !protected
                            && !users
                            && !needs_consent
                            && only_reshown;
                        let reopen = agent_screen_model::launch::should_reopen_windowless(
                            was_running,
                            target.is_some(),
                            agents.is_some(),
                            reason,
                            may_reopen,
                        );
                        if reopen {
                            // A stale record's window may come back as the
                            // reopened one; every other record is an old one.
                            before.retain(|w| !stale_wids.contains(w));
                            before.extend(recorded_after.difference(&stale_wids).copied());
                        } else {
                            before.extend(recorded_after);
                        }
                        before.extend(fresh_on_screen);
                        all_before.extend(fresh_all_ids);
                        if !reopen && windowless.may_reopen && (protected || users || needs_consent)
                        {
                            log::info!(
                                "launch: {name} has no open window, but its window needs the user's word (protected {protected}, the user's {users}, consent {needs_consent}); not reopened"
                            );
                            reopen_refusal = Some("reopen_needs_consent");
                        } else if !reopen && reopen_only.is_some() {
                            reopen_refusal = Some("reopen_failed");
                        }
                        if reopen {
                            // Register the sticky user-input watch BEFORE the
                            // first reopen step so even early user input is
                            // permanently latched (#413).
                            let watch = begin_reopen_watch(pid);
                            let front_before = off(cx, app::frontmost_pid).await;
                            let sent = off(cx, move || app::send_reopen_event(pid)).await;
                            log::info!(
                                "launch: {name} is running with no open windows; sent the reopen event: {sent:?}"
                            );
                            reopen_watch = Some(watch);
                            reopen_cascade = Some(ReopenCascade::new(front_before));
                            closed_reopenable = windowless.reshow;
                            stale_reopen = stale;
                            handled_reopen = true;
                        }
                    }
                }
                if !handled_reopen {
                    if let RunningWindowStop::Missing("no_new_window" | "menus_unreadable") = stop
                        && is_url
                        && agents.is_none()
                        && let Some(url) = target
                        && let Some(window) = held_url_window(core, id, pid, cx).await
                    {
                        if let Some(c) = catch.as_ref() {
                            c.pause(false);
                        }
                        let opened = match open_in_background(
                            path.clone(),
                            Some(url.to_string()),
                            false,
                            &Start::default(),
                            cx,
                        )
                        .await
                        {
                            Some(outcome) => {
                                cx.background_executor()
                                    .spawn(async move {
                                        outcome
                                            .recv_timeout(Duration::from_secs(10))
                                            .unwrap_or(false)
                                    })
                                    .await
                            }
                            None => false,
                        };
                        // Give the catch time to place a new window the URL opens.
                        cx.background_executor()
                            .timer(Duration::from_millis(500))
                            .await;
                        drop(catch);
                        if !opened {
                            return Err(ControlError::failed(format!(
                                "{name} could not open the URL in its window on this display"
                            )));
                        }
                        log::info!(
                            "launch: {name} has no new window; opened the URL in its window {} on this display",
                            window.target.window_id
                        );
                        return Ok(Launched {
                            window: Some(window),
                            was_running: true,
                            reason: Some("display_window"),
                            pid: None,
                            shared: false,
                            turns: None,
                            windows_on: Vec::new(),
                        });
                    }
                    if let Some(active_catch) = catch.take() {
                        active_catch.stop().await;
                    }
                    // Another session has the app's window: name it, so the
                    // agent asks for that window instead of the user to quit.
                    let turns = match stop {
                        RunningWindowStop::Missing(
                            "no_new_window" | "menus_unreadable" | "app_busy",
                        ) => held_turn(core, id, pid, cx).await,
                        _ => None,
                    };
                    return match stop {
                        RunningWindowStop::Failed(err) => Err(err),
                        RunningWindowStop::Missing(reason) if is_url => {
                            let next = match (reason, &turns) {
                                ("just_started" | "still_starting", _) => {
                                    "Wait a few seconds and call launch_app again".to_string()
                                }
                                (_, Some(turn)) => format!(
                                    "Another agent session has its window {}: call place_window with that window_id to ask for it, then call launch_app again with the same open to open the URL in that window. Don't ask the user to quit {name}",
                                    turn.w
                                ),
                                ("app_busy", None) => format!(
                                    "{name} shows a dialog or sheet that blocks a new window: call place_window with app {name} to bring that window onto the display and finish it there, then call launch_app again"
                                ),
                                _ => format!(
                                    "Call place_window with app {name} to bring its window onto the display, then call launch_app again with the same open to open the URL in that window. Don't ask the user to quit {name}"
                                ),
                            };
                            let mut text = format!(
                                "{name} is running and can't open a new window now ({reason}), so the URL was not opened. {next}."
                            );
                            if let Some(turn) = turns {
                                text.push('\n');
                                text.push_str(&window_turn::line(&[turn]));
                            }
                            Err(ControlError::failed(text))
                        }
                        RunningWindowStop::Missing(reason) => {
                            let windows_on = match (reason, &turns) {
                                ("no_new_window" | "menus_unreadable" | "app_busy", None) => {
                                    windows_away(core, id, pid, cx).await
                                }
                                _ => Vec::new(),
                            };
                            if !windows_on.is_empty() {
                                log::info!(
                                    "launch: {name} opened no window ({reason}); its windows are on {windows_on:?}, none on the user's screen"
                                );
                            }
                            Ok(Launched {
                                window: None,
                                was_running,
                                reason: Some(reopen_refusal.unwrap_or(reason)),
                                pid: None,
                                shared: false,
                                turns,
                                windows_on,
                            })
                        }
                    };
                }
            }
        }
    }
    let asked_at = Instant::now();

    // A running app may be the user's: its new window is the one the catch
    // took, never one the user opens meanwhile. A starting app's windows
    // are all Agent Screen's.
    // Off the main thread: reading a window's document asks the app, which
    // may be busy.
    let reopen_only = start.reopen_only;
    let stale_wids: std::collections::HashSet<u32> = stale_reopen.iter().map(|&(_, w)| w).collect();
    let find_ours = |taken: Option<u32>, reopen_watch_id: Option<u64>| {
        let (before, all_before, closed_reopenable, document, page, stale_wids) = (
            before.clone(),
            all_before.clone(),
            closed_reopenable.clone(),
            document.clone(),
            pipe_page.clone(),
            stale_wids.clone(),
        );
        let url = target.filter(|_| is_url).map(String::from);
        async move {
            // The frame of the window that shows the pipe's page now, read
            // beside the system's list so a window being moved still matches.
            let page_frame = page.as_ref().and_then(|(target, _)| {
                devtools::channel(pid, Duration::from_secs(1))?
                    .window_of(target)
                    .map(|(_, frame)| frame)
            });
            let kind = page.as_ref().map(|(_, kind)| *kind);
            // Whether `w` is the window that shows the pipe's page.
            let page_window =
                |w: &windows::Window| match kind? {
                    PageWindow::New | PageWindow::Open => Some(page_frame.is_some_and(|f| {
                        agent_screen_model::agent_browser::same_frame(f, w.bounds)
                    })),
                    // Found by the page it shows, on this display.
                    PageWindow::Frameless => Some(
                        bounds.contains(w.bounds.mid())
                            && url.as_deref().is_none_or(|url| {
                                ax::web_url(w.target).is_some_and(|shown| {
                                    agent_screen_model::launch::same_page(url, &shown)
                                })
                            }),
                    ),
                };
            let in_open_window = matches!(kind, Some(PageWindow::Open | PageWindow::Frameless));
            let all = windows::all();
            if let Some(found) = all.iter().find(|w| {
                w.target.pid == pid
                    && w.layer == 0
                    && reopen_only.is_none_or(|only| only == w.target.window_id)
                    && (in_open_window || !before.contains(&w.target.window_id))
                    && agent_screen_model::launch::answers_launch(
                        was_running,
                        page_window(w),
                        taken == Some(w.target.window_id),
                        // Asked only when nothing else decides: it asks the app.
                        || {
                            document
                                .as_deref()
                                .is_some_and(|d| shows_document(w.target, d))
                        },
                    )
            }) {
                return Some(found.clone());
            }
            // Background reopen fallback (#413): if the app had no open windows
            // and created or ordered front a single main AXWindow without
            // firing `AXWindowCreated`, claim it ONLY when no display owns it,
            // its AXRole is `AXWindow`, the user did not act in the app since
            // the reopen began, and exactly one new or previously off-screen
            // layer-0 window appeared. A window that existed off screen, as
            // WeChat's closed main window, counts once it comes on screen;
            // one a display recorded only as closed (stale) counts too.
            // place_window's reopen of one window takes only that window.
            if let Some(watch_id) = reopen_watch_id
                && taken.is_none()
            {
                let mut candidates = all.into_iter().filter(|w| {
                    w.target.pid == pid
                        && w.layer == 0
                        && reopen_only.is_none_or(|only| only == w.target.window_id)
                        && !before.contains(&w.target.window_id)
                        && (!all_before.contains(&w.target.window_id)
                            || closed_reopenable.contains(&w.target.window_id))
                });
                if let (Some(only), None) = (candidates.next(), candidates.next())
                    && (windows::recorded_owner(only.target.window_id).is_none()
                        || stale_wids.contains(&only.target.window_id))
                    && ax::window_element(only.target).is_some_and(|el| {
                        ax::string_attribute(&el, "AXRole").as_deref() == Some("AXWindow")
                    })
                    && !reopen_watch_user_took(watch_id)
                {
                    return Some(only);
                }
            }
            None
        }
    };
    let mut gave_up = false;
    // A window the busy app still couldn't describe when the launch gave
    // up waiting for it (#270), by its number once known: moved to the
    // display once the app describes it.
    let mut undescribed: Option<Option<u32>> = None;
    // Done with that window: taken, or left where it is.
    let mut passed_undescribed = false;
    // Takes over from `catch` for a file still opening, with no gap between.
    let mut document_catch = None;
    // Every 25 ms for 6 s: the caught window is answered within a tick.
    for tick in 0..240 {
        cx.background_executor()
            .timer(Duration::from_millis(25))
            .await;
        if single_instance_risk && tick % 8 == 0 && off(cx, quit(pid)).await {
            drop(catch);
            return unclaim_and_already_running(core, id, pid, name, &instances_before, cx).await;
        }
        let mut taken = catch.as_ref().and_then(|c| c.taken());
        // A window the busy app couldn't describe as it showed is the
        // catch's too, once the app says it is a window (#270), unless the
        // user has acted in the app since (ADR 0007).
        if taken.is_none()
            && !passed_undescribed
            && let Some(kept) = catch.as_ref().and_then(|c| c.undescribed())
        {
            let before = all_before.clone();
            match off(cx, move || find_undescribed(pid, kept, &before)).await {
                Undescribed::Busy if asked_at.elapsed() < UNDESCRIBED_WAIT => continue,
                // A busy app lists the window only once it answers.
                Undescribed::Busy => {
                    undescribed = Some(kept);
                    break;
                }
                Undescribed::Unsure => {
                    log::info!(
                        "launch: {name} answered, but no window is surely the one it made; left where it is"
                    );
                    passed_undescribed = true;
                }
                Undescribed::Window { id: window, .. } if user_acted_in(pid, asked_at) => {
                    log::info!(
                        "launch: {name} window {window} came while the user acted in the app; left where it is"
                    );
                    passed_undescribed = true;
                }
                Undescribed::Window {
                    id: window,
                    described: true,
                } => taken = Some(window),
                // Waiting for the app to describe it: the launch doesn't
                // give up meanwhile.
                Undescribed::Window { .. } if asked_at.elapsed() < UNDESCRIBED_WAIT => continue,
                Undescribed::Window { id: window, .. } => {
                    undescribed = Some(Some(window));
                    break;
                }
            }
        }
        let open_failed = poll_open(&mut opened);
        // A window already caught is the app's answer; keep it even if
        // `open` reports a failure, so it isn't left unclaimed.
        if open_failed && taken.is_none() {
            return Err(could_not_open());
        }
        // The user stepped into the app during a reopen: its window stays
        // theirs, and no further reopen step goes to an app they use (#413).
        if let Some(watch_id) = reopen_watch.as_ref().map(|w| w.id)
            && off(cx, move || reopen_watch_user_took(watch_id)).await
        {
            log::info!("launch: the user used {name} during its reopen; no further reopen step");
            return Err(ControlError::failed(
                "the user used the app before its window reached the display; it stays with them",
            ));
        }
        // A running app had its chance: stop taking its windows, which may
        // now be the user's. A reopen gives up on its own time.
        if was_running
            && taken.is_none()
            && reopen_cascade.is_none()
            && waited_long_enough(
                asked_for_window,
                asked_at,
                requested_at,
                opened.map(|(_, at)| at),
            )
        {
            document_catch = match document.clone() {
                Some(d) => crate::mac::catch::Catch::for_document(pid, id, screen.clone(), d).await,
                None => None,
            };
            log::debug!(
                "launch: {name} file catch armed: {}",
                document_catch.is_some()
            );
            catch = None;
            gave_up = true;
            break;
        }
        if let Some(fresh) = cx
            .background_executor()
            .spawn(find_ours(taken, reopen_watch.as_ref().map(|w| w.id)))
            .await
        {
            let found = started.elapsed().as_millis();
            let detected = Instant::now();
            // A hold that ended before the window came, on a click or its
            // time limit, left the window free to take the user's keys:
            // hold them again until the hand-back.
            if let Some(user) = user_window
                && asked_for_window
                && !hold.as_ref().is_some_and(|h| h.holding())
            {
                if let Some(ended) = hold.take() {
                    ended.detach();
                }
                hold = start_key_hold(user, cx).await;
                log::debug!(
                    "launch: keys held again for the late window: {}",
                    hold.is_some()
                );
            }
            // A running app's new window is its key window from the start,
            // where the user's typing goes until Agent Screen hands focus
            // back (#110): send the URL now, before placing the window, so
            // that comes sooner. The browser opens it in its key window.
            let opened = open_url_in_new_window(
                fresh.target,
                &path,
                target,
                was_running,
                is_url,
                agents.is_some(),
                cx,
            )
            .await;
            // While the window is placed, watch for the URL, and give the
            // user's window its key focus back the moment it shows: placing
            // takes most of a second, all of it with the user typing into
            // the new window (#110). The focus record is refused in the
            // front app, so it goes through accessibility, as a click would.
            let handback = match (opened, target) {
                (Some(true), Some(url)) => Some(spawn_url_handback(
                    fresh.target,
                    url.to_string(),
                    detected,
                    hold.take(),
                    user_window,
                    cx,
                )),
                _ => None,
            };
            let placed = if let Some(watch) = reopen_watch.take() {
                let watch_id = watch.id;
                let fresh_target = fresh.target;
                let promoted = off(cx, move || promote_reopen_watch(watch_id, fresh_target)).await;
                let Some(token) = promoted else {
                    restore_reopen_front(pid, name, reopen_cascade.as_ref(), true, cx).await;
                    return Err(ControlError::failed(
                        "the user used the app before its window reached the display; it stays with them",
                    ));
                };
                let placed = settle_following(
                    core,
                    fresh.target,
                    id,
                    Follow::Exact,
                    None,
                    Some(token),
                    &stale_reopen,
                    cx,
                )
                .await;
                // Whether the user stepped in, by the promoted token while it
                // is still tracked, or by what settling found before it let
                // the token go: a user-taken answer, or a Kept Window.
                let user_took = placed.as_ref().is_err_and(|e| {
                    e.message == REOPEN_USER_TAKEN_MSG
                        || e.message.starts_with("the user activated or interacted")
                }) || off(cx, move || {
                    reopened_user_took_for(fresh_target, Some(token))
                        || windows::is_users(fresh_target.window_id)
                })
                .await;
                // An app that shows its reopened window may activate itself,
                // as WeChat does, whether or not the window reached the
                // display: the user's front app comes back unless the user
                // has acted in this one since (ADR 0001).
                restore_reopen_front(pid, name, reopen_cascade.as_ref(), user_took, cx).await;
                placed?
            } else {
                settle(core, fresh.target, id, cx).await?
            };
            log::debug!(
                "launch: {name} window at {found} ms, placed at {} ms",
                started.elapsed().as_millis()
            );
            // Whether the running app's new window may give its key focus
            // back to the user's window before the call ends: one asked for
            // with nothing to open, or one that shows the agent's URL.
            let mut settled = was_running && target.is_none();
            if let (Some(opened), Some(target)) = (opened, target) {
                if !opened {
                    return Err(ControlError::failed(format!(
                        "{name} opened a window on the display but not {target}; open it there yourself"
                    )));
                }
                // `open` returns once the URL is sent, not handled; the
                // hand-back comes within 2 s whether the page does or not.
                if let Some(task) = handback {
                    task.await;
                    settled = true;
                }
            }
            // The new window took the app's key focus from the user's
            // window, where they may be typing, as in a browser they use
            // (#110): hand it back now rather than after the page loads.
            // Otherwise the call's end hands it back, as after any input.
            if settled {
                core.update(cx, |c, _| c.forwarder(id)).keys_done().await;
                finish_key_hold(&mut hold, agent_screen_model::key_hold::End::HandedBack, cx).await;
            }
            // A window the agents' instance opens through its pipe shows
            // behind the windows already on the display, such as another
            // Chrome's, which then takes the agent's clicks. Raise it until
            // it is in front at its middle; a raise activates nothing
            // (ADR 0022).
            if windowless || agents.is_some() {
                let target = placed.target;
                let front = off(cx, move || {
                    // `placed.bounds` is relative to the display.
                    let mid = cg::window_bounds(target.window_id)?.mid();
                    let mut front = crate::mac::input::window_at(mid).map(|(w, _)| w);
                    let before = front;
                    for _ in 0..5 {
                        if front == Some(target) {
                            break;
                        }
                        if let Some(w) = ax::window_element(target) {
                            ax::perform(&w, "AXRaise");
                        }
                        std::thread::sleep(Duration::from_millis(100));
                        front = crate::mac::input::window_at(mid).map(|(w, _)| w);
                    }
                    Some((before, front))
                })
                .await;
                log::debug!(
                    "launch: the agents' window {target:?}; in front of it before and after raising: {front:?}"
                );
            }
            // An app started in the background drops the first click on its
            // window, which only makes the window key: spend it here.
            if !was_running {
                core.update(cx, |c, _| c.forwarder(id))
                    .wake(placed.target, placed.bounds);
            }
            // The window is caught and placed: the page's load needs no
            // turn.
            drop(launch_turn.take());
            // A page's buttons work only once its scripts have run: an
            // agent clicking straight after would click a dead page.
            if is_url {
                wait_for_page(placed.target, cx).await;
            }
            keep_catch(core, id, catch, cx);
            // A starting app's later windows, such as a main window after a
            // loading one, may come while it is too busy for the catch.
            if !was_running && !start.agents_start {
                let mut seen = before.clone();
                seen.insert(placed.target.window_id);
                watch_cold_start(core, id, pid, seen, true, launched_at, screen.clone(), cx);
            }
            log::debug!(
                "launch: {name} answered at {} ms",
                started.elapsed().as_millis()
            );
            return Ok(Launched {
                window: Some(placed),
                was_running,
                reason: None,
                pid: (!was_running).then_some(pid),
                shared: false,
                turns: None,
                windows_on: Vec::new(),
            });
        }
        // A background reopen goes on to its next step while no window came
        // (#413): `open -g`, then the app's Window menu, then it gives up.
        // Only after `find_ours` looked, so a window that just came is
        // claimed rather than sent another step or given up on.
        if taken.is_none()
            && let Some(cascade) = reopen_cascade.as_mut()
        {
            let mut step = cascade.due();
            // Each fallback step asks again: the app may have become a
            // Protected App, a window it would show again Kept or taken
            // back, or the display ended or entered a Takeover meanwhile.
            if matches!(
                step,
                Some(ReopenStep::OpenInBackground | ReopenStep::WindowMenu)
            ) {
                let bundle = off(cx, move || app::bundle_id(pid)).await;
                let unrestricted = crate::autonomy::unrestricted();
                let reshow = closed_reopenable.clone();
                let (live, consented) = core.read_with(cx, |c, _| {
                    let live = c
                        .displays
                        .get(id)
                        .is_some_and(|d| d.is_live() && !d.takeover);
                    let consented = (unrestricted || !c.autonomy.protected(bundle.as_deref()))
                        && !reshow.iter().any(|&w| {
                            c.autonomy.kept.contains(w)
                                || c.displays.list.iter().any(|d| d.returned.contains(&w))
                                || windows::is_users(w)
                        });
                    (live, consented)
                });
                if !live || !consented {
                    log::info!(
                        "launch: {name}'s reopen stops before its next step (display live {live}, consented {consented})"
                    );
                    if !consented {
                        reopen_refusal = Some("reopen_needs_consent");
                    }
                    step = Some(ReopenStep::GiveUp);
                }
            }
            // `open -g` acts on the bundle path: once the reopened process
            // has exited it would cold-start a replacement instead.
            if matches!(step, Some(ReopenStep::OpenInBackground)) {
                let bundle_path = path.to_path_buf();
                let exited = off(cx, move || !app::is_bundle_pid_running(pid, &bundle_path)).await;
                if exited {
                    log::info!("launch: {name} exited before open -g; its reopen gives up");
                    step = Some(ReopenStep::GiveUp);
                }
            }
            match step {
                Some(ReopenStep::OpenInBackground) => {
                    log::info!(
                        "launch: {name} showed no window for the reopen event; opening it with open -g"
                    );
                    // Its outcome doesn't matter: the next step follows on time.
                    let _ =
                        open_in_background(path.to_path_buf(), None, false, &Start::default(), cx)
                            .await;
                }
                Some(ReopenStep::WindowMenu) => {
                    let pressed =
                        off(cx, move || ax::press_reopen_item(pid, &app::names(pid))).await;
                    log::info!(
                        "launch: {name} showed no window for open -g; its Window menu item pressed: {pressed}"
                    );
                }
                Some(ReopenStep::GiveUp) => {
                    log::info!("launch: {name} showed no window for any reopen step");
                    let watch_id = reopen_watch.as_ref().map(|w| w.id);
                    let user_took =
                        off(cx, move || watch_id.is_some_and(reopen_watch_user_took)).await;
                    restore_reopen_front(pid, name, reopen_cascade.as_ref(), user_took, cx).await;
                    catch = None;
                    gave_up = true;
                    break;
                }
                None => {}
            }
        }
    }
    drop(launch_turn);
    keep_catch(core, id, catch, cx);
    log::debug!("launch: {name} made no window of Agent Screen's (gave up early: {gave_up})");
    // A locked screen or a stuck lock-screen shield makes Accessibility
    // hide every window, which reads as a busy or still-starting app
    // (#423): say so instead. The watches below still adopt a late window.
    let lock_why = off(cx, ax::lock_shield_error_message).await;
    let lock_error = |why: &str| {
        ControlError::failed(format!("{name} has no window Agent Screen can see: {why}"))
    };
    if let Some(window) = undescribed {
        finish_key_hold(&mut hold, agent_screen_model::key_hold::End::NoWindow, cx).await;
        adopt_undescribed(
            core.clone(),
            id,
            pid,
            path.clone(),
            window,
            all_before.clone(),
            asked_at,
            user_window,
            cx,
        );
        if let Some(why) = lock_why {
            return Err(lock_error(why));
        }
        return Err(ControlError::failed(format!(
            "{name} made a new window but was too busy to say what it is within {} s{}. Agent Screen moves that window onto this display once {name} answers, unless the user acts in {name} first: call list_windows in a few seconds, then act in it",
            UNDESCRIBED_WAIT.as_secs(),
            if target.is_some() && is_url {
                ", so the URL was not opened in it"
            } else {
                ""
            }
        )));
    }
    finish_key_hold(&mut hold, agent_screen_model::key_hold::End::NoWindow, cx).await;
    // A slow launch can open its window after we stop waiting. Keep watching
    // so it does not stay on the user's screen: for an app Agent Screen
    // started, any new window; for a running app, the one showing the file.
    let (shown_already, watching) = watch_late_document(
        core,
        id,
        pid,
        &before,
        document,
        document_catch.take(),
        launching.take(),
        cx,
    )
    .await;
    if !watching && !was_running {
        // The kept catch takes the first window the moment it opens, unless
        // the user is clicking or typing then; the watch is for an app that
        // won't take observers yet. The cold start counts from the launch.
        watch_cold_start(
            core,
            id,
            pid,
            before,
            false,
            launched_at,
            screen.clone(),
            cx,
        );
    }
    if let Some(why) = lock_why {
        return Err(lock_error(why));
    }
    // Another session may have the app's window: name it, as the early
    // stop does, instead of advising the user to quit the app.
    let turns = if was_running {
        held_turn(core, id, pid, cx).await
    } else {
        None
    };
    // The URL waits for the new window, which never came: opening it now
    // would add a tab to whatever window the user has in front.
    if was_running && is_url {
        let mut text = match &turns {
            Some(turn) => format!(
                "{name} opened no new window, so the URL was not opened. Another agent session has its window {}: call place_window with that window_id to ask for it, then call launch_app again with the same open. Don't ask the user to quit {name}.",
                turn.w
            ),
            None => format!(
                "{name} opened no new window, so the URL was not opened. Call place_window with app {name} to bring its window onto the display, then call launch_app again with the same open. Don't ask the user to quit {name}."
            ),
        };
        if let Some(turn) = turns {
            text.push('\n');
            text.push_str(&window_turn::line(&[turn]));
        }
        return Err(ControlError::failed(text));
    }
    Ok(Launched {
        window: None,
        was_running,
        pid: (!was_running).then_some(pid),
        shared: false,
        turns,
        windows_on: Vec::new(),
        reason: Some(if !was_running {
            "still_starting"
        } else if reopen_cascade.is_some() {
            // Running with no open window, and the reopen showed none, or
            // stopped as its window came to need the user's word.
            reopen_refusal.unwrap_or("reopen_failed")
        } else if asked_for_window {
            "no_new_window"
        } else if shown_already {
            "existing_window"
        } else {
            "still_opening"
        }),
    })
}

/// The answer when the instance a launch started quit at once, as an app
/// that allows one instance does, passing its arguments to the running one
/// (#29): that instance's window on the display, or an error that says the
/// app is already running.
async fn already_running(
    core: &Entity<Core>,
    id: DisplayId,
    name: &str,
    running: &[i32],
    cx: &mut AsyncApp,
) -> Result<Launched, ControlError> {
    log::info!(
        "launch: {name} quit at once; it allows one instance, already running as {running:?}"
    );
    let on_display: std::collections::HashSet<u32> = core.read_with(cx, |c, _| {
        c.displays
            .get(id)
            .map(|d| d.records.keys().copied().collect())
            .unwrap_or_default()
    });
    let running = running.to_vec();
    let theirs = running.clone();
    let window = off(cx, move || {
        windows::on_display(id).into_iter().find(|w| {
            theirs.contains(&w.target.pid)
                && w.layer == 0
                && on_display.contains(&w.target.window_id)
        })
    })
    .await;
    match window {
        Some(window) => Ok(Launched {
            window: Some(window),
            was_running: true,
            reason: Some("already_running"),
            pid: None,
            shared: false,
            turns: None,
            windows_on: Vec::new(),
        }),
        None => Err(ControlError::failed(format!(
            "{name} is already running (pid {}) and allows only one instance: the new instance quit at once and passed its arguments to the running one, which has no window on this display. Ask the user to quit {name}, then call launch_app again; or call launch_app without arguments and environment to ask the running app for a new window",
            running.first().copied().unwrap_or_default()
        ))),
    }
}

/// What a launch opens in place of `target`, if anything: a file URL's file
/// for an app that isn't a browser, and a file path's URL for a browser,
/// which opens either as a page. A file URL's file must exist; open_target
/// checked a path's.
fn file_target(target: Option<&str>, browser: bool) -> Result<Option<String>, ControlError> {
    if let Some(path) = target.filter(|t| browser && t.starts_with('/')) {
        return Ok(Some(agent_screen_model::launch::file_url(path)));
    }
    let Some(url) = target.filter(|t| t.starts_with("file://")) else {
        return Ok(None);
    };
    let path = ax::file_url_path(url)
        .ok_or_else(|| ControlError::invalid(format!("{url} isn't a file URL")))?;
    if !path.exists() {
        return Err(ControlError::not_found(format!(
            "no file at {}",
            path.display()
        )));
    }
    Ok((!browser).then(|| path.to_string_lossy().into_owned()))
}

/// Whether a window shows a file, by its AXDocument URL.
fn shows_document(target: WindowTarget, path: &std::path::Path) -> bool {
    ax::window_element(target)
        .and_then(|w| ax::document_path(&w))
        .is_some_and(|p| p == path)
}

/// Whether a running app has had its time to make the window Agent Screen
/// asked for: counted from Command-N, or from when `open` returned, and
/// never longer than RUNNING_APP_TURN from the request.
fn waited_long_enough(
    asked_for_window: bool,
    asked_at: Instant,
    requested_at: Instant,
    opened_at: Option<Instant>,
) -> bool {
    if asked_for_window {
        asked_at.elapsed() > ASKED_WINDOW_WAIT
    } else {
        requested_at.elapsed() > running_app_turn()
            || opened_at.is_some_and(|at| at.elapsed() > OPENED_WINDOW_WAIT)
    }
}

/// Place a new window and wait until it is really on the display. A window
/// manager may not know about a window for a moment after it appears.
async fn settle(
    core: &Entity<Core>,
    target: WindowTarget,
    id: DisplayId,
    cx: &mut AsyncApp,
) -> Result<windows::Window, ControlError> {
    settle_following(core, target, id, Follow::App, None, None, &[], cx).await
}

/// `settle` for this window only, adopted after the action that started
/// at `acted`: if it closes, no other window of its app is placed instead,
/// and once a newer action supersedes that one, nothing is claimed or
/// moved (#342).
async fn settle_exact(
    core: &Entity<Core>,
    target: WindowTarget,
    id: DisplayId,
    acted: Instant,
    cx: &mut AsyncApp,
) -> Result<windows::Window, ControlError> {
    settle_following(core, target, id, Follow::Exact, Some(acted), None, &[], cx).await
}

struct ReopenWatch {
    pid: i32,
    started_at: Instant,
    user_took: bool,
}

#[derive(Clone, Copy)]
struct ReopenEntry {
    token: u64,
    pid: i32,
    started_at: Instant,
    user_took: bool,
}

#[derive(Default)]
struct ReopenState {
    next_token: u64,
    watches: std::collections::HashMap<u64, ReopenWatch>,
    windows: std::collections::HashMap<u32, ReopenEntry>,
    /// Count of explicit Hand Overs currently in flight per window ID so an
    /// older reopen rollback never moves a window during a newer Hand Over (#413).
    in_flight_handover: std::collections::HashMap<u32, usize>,
    /// Timestamped window IDs clicked while at least one reopen watch or
    /// reopened window was active, resolved off the main thread under
    /// `REOPEN_CLICK_RESOLVE` so concurrent checks never bypass pending clicks
    /// and older clicks never latch newer watches (#413).
    pending_clicks: Vec<(Instant, u32)>,
}

impl ReopenState {
    fn begin_watch(&mut self, pid: i32, started_at: Instant) -> u64 {
        self.next_token += 1;
        let id = self.next_token;
        self.watches.insert(
            id,
            ReopenWatch {
                pid,
                started_at,
                user_took: false,
            },
        );
        id
    }

    fn note_pid_activated(&mut self, pid: i32) {
        for w in self.watches.values_mut() {
            if w.pid == pid {
                w.user_took = true;
            }
        }
        for e in self.windows.values_mut() {
            if e.pid == pid {
                e.user_took = true;
            }
        }
    }

    fn note_pid_clicked_at(&mut self, pid: i32, at: Instant) {
        for w in self.watches.values_mut() {
            if w.pid == pid && w.started_at <= at {
                w.user_took = true;
            }
        }
        for e in self.windows.values_mut() {
            if e.pid == pid && e.started_at <= at {
                e.user_took = true;
            }
        }
    }

    fn note_user_input(&mut self, towards: crate::mac::catch::Towards, at: Instant) {
        if self.watches.is_empty() && self.windows.is_empty() {
            return;
        }
        match towards {
            crate::mac::catch::Towards::App(pid) => self.note_pid_clicked_at(pid, at),
            crate::mac::catch::Towards::Window(wid, front) => {
                if let Some(entry) = self.windows.get_mut(&wid)
                    && entry.started_at <= at
                {
                    entry.user_took = true;
                }
                if let Some(pid) = front {
                    self.note_pid_clicked_at(pid, at);
                }
                let has_unlatched = self.watches.values().any(|w| !w.user_took)
                    || self.windows.values().any(|e| !e.user_took);
                if has_unlatched && self.pending_clicks.len() < 256 {
                    if let Some(existing) = self.pending_clicks.iter_mut().find(|(_, w)| *w == wid)
                    {
                        existing.0 = existing.0.max(at);
                    } else {
                        self.pending_clicks.push((at, wid));
                    }
                }
            }
            crate::mac::catch::Towards::Unknown => {}
        }
    }

    fn apply_resolved_clicks(&mut self, clicks: &[(Instant, i32)]) {
        for &(at, pid) in clicks {
            self.note_pid_clicked_at(pid, at);
        }
    }

    fn promote_watch(
        &mut self,
        watch_id: u64,
        target: WindowTarget,
        prune: Option<(&std::collections::HashSet<u32>, u64)>,
    ) -> Option<u64> {
        let watch = self.watches.remove(&watch_id)?;
        if watch.user_took || watch.pid != target.pid {
            return None;
        }
        if let Some((live, prune_before_token)) = prune {
            // Only prune entries whose token existed BEFORE the CG snapshot
            // started, so a concurrent promotion cannot be deleted by an older
            // snapshot (#413).
            self.windows.retain(|wid, entry| {
                *wid == target.window_id || entry.token > prune_before_token || live.contains(wid)
            });
        }
        self.next_token += 1;
        let token = self.next_token;
        self.windows.insert(
            target.window_id,
            ReopenEntry {
                token,
                pid: target.pid,
                started_at: watch.started_at,
                user_took: false,
            },
        );
        Some(token)
    }

    /// Read-only lookup: never deletes an entry owned by a different PID so a
    /// stale guard holding a recycled window ID cannot erase a newer window's
    /// valid token (#413).
    fn token_for(&self, target: WindowTarget) -> Option<u64> {
        self.windows
            .get(&target.window_id)
            .filter(|e| e.pid == target.pid)
            .map(|e| e.token)
    }

    fn handover_in_flight(&self, window: u32) -> bool {
        self.in_flight_handover.get(&window).copied().unwrap_or(0) > 0
    }

    fn forget(&mut self, window: u32) {
        self.windows.remove(&window);
        if self.watches.is_empty() && self.windows.is_empty() {
            self.pending_clicks.clear();
        }
    }

    fn forget_for_pid(&mut self, target: WindowTarget) {
        if self
            .windows
            .get(&target.window_id)
            .is_some_and(|e| e.pid == target.pid)
        {
            self.forget(target.window_id);
        }
    }

    fn forget_if_token(&mut self, target: WindowTarget, token: u64) {
        if self
            .windows
            .get(&target.window_id)
            .is_some_and(|e| e.pid == target.pid && e.token == token)
        {
            self.forget(target.window_id);
        }
    }
}

/// Active windowless-reopen watches and reopened windows (#413).
/// User activation and input events permanently latch `user_took = true` so
/// neither transient activation nor `USER_INPUT` pruning can lose user intent.
static REOPEN: std::sync::LazyLock<std::sync::Mutex<ReopenState>> =
    std::sync::LazyLock::new(Default::default);

/// Serializes off-thread resolution of `pending_clicks` so a concurrent move
/// cannot observe an empty queue while an earlier resolver is still looking up
/// window owners (#413).
static REOPEN_CLICK_RESOLVE: std::sync::LazyLock<std::sync::Mutex<()>> =
    std::sync::LazyLock::new(Default::default);

pub(crate) struct ReopenHandoverGuard {
    window: u32,
}

impl Drop for ReopenHandoverGuard {
    fn drop(&mut self) {
        let mut state = REOPEN.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(count) = state.in_flight_handover.get_mut(&self.window) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                state.in_flight_handover.remove(&self.window);
            }
        }
    }
}

pub(crate) fn begin_reopen_handover(window: u32) -> ReopenHandoverGuard {
    let mut state = REOPEN.lock().unwrap_or_else(|e| e.into_inner());
    *state.in_flight_handover.entry(window).or_insert(0) += 1;
    ReopenHandoverGuard { window }
}

struct ReopenWatchGuard {
    id: u64,
}

impl Drop for ReopenWatchGuard {
    fn drop(&mut self) {
        let mut state = REOPEN.lock().unwrap_or_else(|e| e.into_inner());
        state.watches.remove(&self.id);
        if state.watches.is_empty() && state.windows.is_empty() {
            state.pending_clicks.clear();
        }
    }
}

fn begin_reopen_watch(pid: i32) -> ReopenWatchGuard {
    let id = REOPEN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .begin_watch(pid, Instant::now());
    ReopenWatchGuard { id }
}

/// An app came to the front. While a reopen of it is watched, only the
/// user's own Dock click or launcher key latches the watch: an app that
/// shows its reopened window may activate itself, as WeChat does, and that
/// is no sign the user took it (#413).
pub(crate) fn note_reopen_pid_activated(pid: i32) {
    let watched = {
        let state = REOPEN.lock().unwrap_or_else(|e| e.into_inner());
        state.watches.values().any(|w| w.pid == pid) || state.windows.values().any(|e| e.pid == pid)
    };
    if !watched {
        return;
    }
    let front = crate::mac::catch::activation_front(pid);
    if !matches!(
        front,
        agent_screen_model::transit::Front::UserGesture { .. }
    ) {
        log::info!("reopen: pid {pid} came to the front by itself ({front:?}); still the agent's");
        return;
    }
    REOPEN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .note_pid_activated(pid);
}

/// The steps of a background reopen after the reopen event (#413).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReopenStep {
    /// `open -g`, which LaunchServices turns into its own reopen.
    OpenInBackground,
    /// The app's Window menu item for its main window.
    WindowMenu,
    /// No step showed a window.
    GiveUp,
}

/// Give the user's front app back when the app a reopen asked activated
/// itself, as WeChat does as it shows its window (ADR 0001, #413): only
/// while that app is still in front and the user hasn't acted in it since
/// the reopen began, and neither its sticky watch nor its promoted token
/// (`user_took`) ever saw the user step in. On every way a reopen ends: its
/// window placed or not, the user stepping in, or no window coming.
async fn restore_reopen_front(
    pid: i32,
    name: &str,
    cascade: Option<&ReopenCascade>,
    user_took: bool,
    cx: &mut AsyncApp,
) {
    let Some(cascade) = cascade else { return };
    // The sticky watch or the promoted token saw the user step in: the app
    // is theirs to have in front, even once the recent input aged out.
    if user_took {
        return;
    }
    let Some(front) = cascade.front_before.filter(|&front| front != pid) else {
        return;
    };
    let started = cascade.started;
    // Keys typed to the app since don't count: they went to it because it
    // came to the front. NSRunningApplication's activate from a background
    // app is only a request: WindowServer's front process goes back first.
    let restored = off(cx, move || {
        app::frontmost_pid() == Some(pid)
            && !crate::mac::catch::user_brought_forward(pid, started)
            && crate::mac::launch_front::give_back(pid, front, started)
    })
    .await;
    if restored {
        log::info!(
            "launch: {name} activated itself during its reopen; the user's front app {front} is back"
        );
    }
}

/// Where a background reopen is (#413): the reopen event went at `started`;
/// `open -g` follows 800 ms on, the Window menu 1.5 s after that, and it
/// gives up 1.5 s later.
struct ReopenCascade {
    started: Instant,
    next: usize,
    /// The user's front app before the reopen, given back if the app
    /// activates itself as its window shows.
    front_before: Option<i32>,
}

impl ReopenCascade {
    const STEPS: [(u64, ReopenStep); 3] = [
        (800, ReopenStep::OpenInBackground),
        (2_300, ReopenStep::WindowMenu),
        (3_800, ReopenStep::GiveUp),
    ];

    fn new(front_before: Option<i32>) -> Self {
        Self {
            started: Instant::now(),
            next: 0,
            front_before,
        }
    }

    /// The step due now, once each.
    fn due(&mut self) -> Option<ReopenStep> {
        let (at, step) = *Self::STEPS.get(self.next)?;
        if self.started.elapsed() < Duration::from_millis(at) {
            return None;
        }
        self.next += 1;
        Some(step)
    }
}

pub(crate) fn note_reopen_user_input(towards: crate::mac::catch::Towards) {
    REOPEN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .note_user_input(towards, Instant::now());
}

fn flush_pending_reopen_clicks() {
    let _resolve_guard = REOPEN_CLICK_RESOLVE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let clicks = {
        let mut state = REOPEN.lock().unwrap_or_else(|e| e.into_inner());
        if state.pending_clicks.is_empty() {
            return;
        }
        std::mem::take(&mut state.pending_clicks)
    };
    let resolved: Vec<(Instant, i32)> = clicks
        .into_iter()
        .filter_map(|(at, wid)| cg::listed(wid).map(|w| (at, w.pid)))
        .collect();
    if !resolved.is_empty() {
        REOPEN
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .apply_resolved_clicks(&resolved);
    }
}

fn reopen_watch_user_took(watch_id: u64) -> bool {
    flush_pending_reopen_clicks();
    let check = {
        let state = REOPEN.lock().unwrap_or_else(|e| e.into_inner());
        let Some(watch) = state.watches.get(&watch_id) else {
            return true;
        };
        if watch.user_took {
            return true;
        }
        (watch.pid, watch.started_at)
    };
    // Only the user's own input counts: an app that shows its reopened
    // window may activate itself, as WeChat does (#413).
    if user_acted_in(check.0, check.1) {
        let mut state = REOPEN.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(watch) = state.watches.get_mut(&watch_id) {
            watch.user_took = true;
        }
        return true;
    }
    // Recheck after OS probes so a transient activation or resolved click
    // latched during the probe is never missed (#413).
    flush_pending_reopen_clicks();
    let state = REOPEN.lock().unwrap_or_else(|e| e.into_inner());
    state.watches.get(&watch_id).is_none_or(|w| w.user_took)
}

fn promote_reopen_watch(watch_id: u64, target: WindowTarget) -> Option<u64> {
    if reopen_watch_user_took(watch_id) {
        REOPEN
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .watches
            .remove(&watch_id);
        return None;
    }
    let prune_before_token = REOPEN.lock().unwrap_or_else(|e| e.into_inner()).next_token;
    let live_ids = cg::all_ids();
    flush_pending_reopen_clicks();
    REOPEN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .promote_watch(watch_id, target, Some((&live_ids, prune_before_token)))
}

pub(crate) fn forget_reopened(window: u32) {
    REOPEN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .forget(window);
}

pub(crate) fn forget_reopened_for_pid(target: WindowTarget) {
    REOPEN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .forget_for_pid(target);
}

fn forget_reopened_if_token(target: WindowTarget, token: u64) {
    REOPEN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .forget_if_token(target, token);
}

pub(crate) fn reopened_token(target: WindowTarget) -> Option<u64> {
    REOPEN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .token_for(target)
}

/// Whether `token` still identifies `target`'s active reopen AND no explicit
/// Hand Over is currently in flight for `target.window_id` (#413).
pub(crate) fn reopened_can_return(target: WindowTarget, token: u64) -> bool {
    let state = REOPEN.lock().unwrap_or_else(|e| e.into_inner());
    state.token_for(target) == Some(token) && !state.handover_in_flight(target.window_id)
}

/// Whether `target` is tracked by `REOPEN` (matching `expected_token` if set)
/// and the user has activated or used its app since the reopen started.
/// Blocking; latches `user_took = true` permanently on first observation.
pub(crate) fn reopened_user_took_for(target: WindowTarget, expected_token: Option<u64>) -> bool {
    flush_pending_reopen_clicks();
    let entry = {
        let state = REOPEN.lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = state.windows.get(&target.window_id).copied() else {
            return false;
        };
        if entry.pid != target.pid {
            return false;
        }
        if expected_token.is_some_and(|tok| entry.token != tok) {
            return false;
        }
        if entry.user_took {
            return true;
        }
        entry
    };
    if user_acted_in(entry.pid, entry.started_at) {
        let mut state = REOPEN.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(current) = state.windows.get_mut(&target.window_id)
            && current.token == entry.token
            && current.pid == entry.pid
        {
            current.user_took = true;
        }
        return true;
    }
    // Recheck after OS probes so a transient activation or resolved click
    // latched during the probe is never missed (#413).
    flush_pending_reopen_clicks();
    let state = REOPEN.lock().unwrap_or_else(|e| e.into_inner());
    state
        .windows
        .get(&target.window_id)
        .is_some_and(|cur| cur.token == entry.token && cur.pid == entry.pid && cur.user_took)
}

/// The user stepped in on a reopened window: it is theirs, as if they took
/// it back, so no display of the session places it again and Autonomy Mode
/// treats it as a Kept Window (#413).
pub(crate) fn keep_reopened_with_user(c: &mut Core, id: DisplayId, target: WindowTarget) {
    forget_reopened(target.window_id);
    let _ = c.displays.give_back(id, target);
    c.autonomy.keep(target.window_id);
}

/// A reopen's window did not settle on display `id`: let `id`'s claim on
/// `window` go when it is still the one this settle made, and put every
/// stale record the claim took over back as it was, disposition and `left`
/// included, unless some display records the window again.
fn release_reopen_claim(
    c: &mut Core,
    id: DisplayId,
    initial: (crate::model::DisplayKind, u64),
    window: u32,
    claimed_serial: Option<u64>,
    moved_stale: &[(DisplayId, crate::model::Record)],
) {
    if same_lifetime_in(c, id, Some(initial))
        && c.displays
            .get(id)
            .is_some_and(|d| d.record_serial(window) == claimed_serial)
    {
        c.displays.forget_on_if(id, window, claimed_serial);
    }
    // Decided once, before any restore: restoring the first record makes the
    // window recorded again, which must not skip the rest.
    let no_other_owner = c
        .displays
        .get(id)
        .is_none_or(|x| !x.records.contains_key(&window))
        && c.displays.recorded_display_of(window).is_none();
    if !no_other_owner {
        return;
    }
    for (d, r) in moved_stale {
        let wid = r.target.window_id;
        if !c
            .displays
            .get(*d)
            .is_some_and(|x| x.records.contains_key(&wid))
        {
            c.displays.restore_record(*d, r.clone());
        }
    }
}

/// The user took a reopened window but it was not kept with them (hidden,
/// minimized or closed meanwhile): unless it sits on display `id`, the
/// provisional claim goes and the stale records it took over come back.
#[allow(clippy::too_many_arguments)]
async fn release_user_took_claim(
    core: &Entity<Core>,
    id: DisplayId,
    initial: (crate::model::DisplayKind, u64),
    target: WindowTarget,
    tok: u64,
    claimed_serial: Option<u64>,
    moved_stale: &[(DisplayId, crate::model::Record)],
    cx: &mut AsyncApp,
) {
    if off(cx, move || windows::physically_on_display(id, target)).await {
        return;
    }
    forget_reopened_if_token(target, tok);
    core.update(cx, |c, cx| {
        release_reopen_claim(
            c,
            id,
            initial,
            target.window_id,
            claimed_serial,
            moved_stale,
        );
        cx.notify();
    });
}

/// Claim and place `target` on display `id`, following its app to another
/// window per `follow`. A reopened window (`reopen_token`) is claimed only
/// while no display has it but by a record in `stale`, those a reopen found
/// of its closed windows: that record moves here with its Origin and Home,
/// so a Handover stays one. None is touched unless the claim goes ahead,
/// and one put back if the window can't be placed.
#[allow(clippy::too_many_arguments)]
async fn settle_following(
    core: &Entity<Core>,
    mut target: WindowTarget,
    id: DisplayId,
    follow: Follow,
    action: Option<Instant>,
    reopen_token: Option<u64>,
    stale: &[(DisplayId, u32)],
    cx: &mut AsyncApp,
) -> Result<windows::Window, ControlError> {
    let Some(initial) = core.read_with(cx, |c, _| {
        c.displays
            .get(id)
            .filter(|d| d.is_live() && !d.takeover)
            .map(|d| (d.kind, d.lifetime))
    }) else {
        return Err(ended_during(core, id, cx));
    };
    let superseded = |window: u32| {
        ControlError::failed(format!(
            "a newer action on display {id} came before window {window} moved"
        ))
    };
    let current = |action: Option<Instant>| action.is_none_or(|at| same_action(id, at));
    if !current(action) {
        return Err(superseded(target.window_id));
    }
    if let Some(tok) = reopen_token
        && off(cx, move || {
            !reopened_can_return(target, tok) || reopened_user_took_for(target, Some(tok))
        })
        .await
    {
        forget_reopened_if_token(target, tok);
        return Err(ControlError::failed(
            "the user activated or interacted with the app before its window reached the display; it stays with them",
        ));
    }
    let origin = core.read_with(cx, |c, _| c.displays.adopted_origin(id, target.pid));
    // The stale records the reopen's claim took over, to put back if the
    // window can't be placed.
    let mut moved_stale: Vec<(DisplayId, crate::model::Record)> = Vec::new();
    let mut claimed_serial = if let Some(tok) = reopen_token {
        let bundle = off(cx, move || app::bundle_id(target.pid)).await;
        let unrestricted = crate::autonomy::unrestricted();
        let wid = target.window_id;
        // Atomically verify no other display claimed or started handing over
        // this window in the gap after `find_ours`, and that it is no Kept
        // Window, none the user took back, and no Protected App's while No
        // restrictions is off (#413).
        let claimed = core.update(cx, |c, cx| {
            let live_and_ready = same_lifetime_in(c, id, Some(initial))
                && c.displays
                    .get(id)
                    .is_some_and(|d| d.is_live() && !d.takeover);
            let consented = !c.autonomy.kept.contains(wid)
                && !c.displays.get(id).is_some_and(|d| d.returned.contains(&wid))
                && !windows::is_users(wid)
                && (unrestricted || !c.autonomy.protected(bundle.as_deref()));
            let handing = c.displays.list.iter().any(|d| d.is_handing_over(wid));
            // Every record of it is one the reopen found stale.
            let records: Vec<(DisplayId, crate::model::Record)> = c
                .displays
                .list
                .iter()
                .filter_map(|d| d.records.get(&wid).map(|r| (d.id, r.clone())))
                .collect();
            let only_stale = records
                .iter()
                .all(|(d, r)| r.target == target && stale.contains(&(*d, wid)));
            if !live_and_ready
                || !consented
                || handing
                || !only_stale
                || !reopened_can_return(target, tok)
            {
                return None;
            }
            // A Handover stays one, with its way home; otherwise the stale
            // record's Origin, or the display's for the app.
            let (origin, home) = records
                .iter()
                .find(|(_, r)| r.origin == Origin::HandedOver)
                .or(records.first())
                .map_or((origin, None), |(_, r)| (r.origin, r.home.clone()));
            for (d, _) in &records {
                log::info!(
                    "launch: display {d}'s stale record of window {wid} moves to display {id} with the reopen"
                );
                c.displays.forget_on(*d, wid);
            }
            let serial = c.displays.claim_on(id, target, origin, home);
            if serial.is_some() {
                cx.notify();
            }
            Some((serial, records))
        });
        let Some((serial @ Some(_), records)) = claimed else {
            forget_reopened_if_token(target, tok);
            return Err(ControlError::failed(
                "the window was claimed or handed over to another display, or became the user's, before reopen settled",
            ));
        };
        moved_stale = records;
        serial
    } else {
        claim(core, id, target, origin, cx)
    };
    // AeroSpace may take a placed window back to its own layout a moment
    // later; then look again a while after, and `guard_placed` keeps
    // looking for 3 s past the answer. Even one that ignores Agent Displays
    // does: it files a new window that opened on the user's screen in their
    // workspace, and a layout pass begun before the window moved puts it
    // back there. Without AeroSpace a window placed is a window held.
    let aerospace_takes = cx
        .background_executor()
        .spawn(async { crate::mac::aerospace::AeroSpace::current().is_some() })
        .await;
    let look = if aerospace_takes { 200 } else { 30 };
    let mut last_error = None;
    for _ in 0..12 {
        if !takes_windows(core, id, cx) {
            if !moved_stale.is_empty() && !held(target, id, cx).await {
                core.update(cx, |c, cx| {
                    release_reopen_claim(
                        c,
                        id,
                        initial,
                        target.window_id,
                        claimed_serial,
                        &moved_stale,
                    );
                    cx.notify();
                });
            }
            return Err(ended_during(core, id, cx));
        }
        // An app given a file may close the window it opened first and show
        // the document in another, as Pages does importing text: follow the
        // app to that one.
        let (closed, other) = replacement(core, target, follow, cx).await;
        match new_window::next(follow, closed, other) {
            Next::Keep => {}
            Next::Switch(other) => {
                log::info!(
                    "window {} closed while placing; following {} of the same app",
                    target.window_id,
                    other.window_id
                );
                target = other;
                claimed_serial = claim(core, id, target, origin, cx);
            }
            Next::Stop => {
                if let Some(tok) = reopen_token {
                    forget_reopened_if_token(target, tok);
                } else {
                    forget_reopened_for_pid(target);
                }
                core.update(cx, |c, cx| {
                    if same_lifetime_in(c, id, Some(initial)) {
                        c.displays
                            .forget_on_if(id, target.window_id, claimed_serial);
                    }
                    release_reopen_claim(
                        c,
                        id,
                        initial,
                        target.window_id,
                        claimed_serial,
                        &moved_stale,
                    );
                    cx.notify();
                });
                return Err(ControlError::failed(format!(
                    "window {} closed before it reached the display",
                    target.window_id
                )));
            }
        }
        if !current(action) {
            // Claimed but not on the display: not the agent's after all.
            if !held(target, id, cx).await {
                core.update(cx, |c, cx| {
                    if same_lifetime_in(c, id, Some(initial)) {
                        c.displays
                            .forget_on_if(id, target.window_id, claimed_serial);
                    }
                    release_reopen_claim(
                        c,
                        id,
                        initial,
                        target.window_id,
                        claimed_serial,
                        &moved_stale,
                    );
                    cx.notify();
                });
            }
            return Err(superseded(target.window_id));
        }
        if let Some(tok) = reopen_token {
            if claimed_serial.is_some_and(|ser| {
                !windows::has_record_serial(id, initial.1, target.window_id, ser, None)
            }) {
                return Err(ControlError::failed(
                    "the window's ownership changed before reopen settled",
                ));
            }
            if !reopened_can_return(target, tok) {
                return Err(ControlError::failed(REOPEN_USER_TAKEN_MSG));
            }
            if off(cx, move || reopened_user_took_for(target, Some(tok))).await
                && !held(target, id, cx).await
            {
                let off_id = off(cx, move || {
                    windows::return_reopened_if(target, id, || {
                        reopened_can_return(target, tok)
                            && claimed_serial.is_none_or(|ser| {
                                windows::has_record_serial(
                                    id,
                                    initial.1,
                                    target.window_id,
                                    ser,
                                    None,
                                )
                            })
                    })
                })
                .await;
                let kept = off_id
                    && core.update(cx, |c, cx| {
                        windows::try_in_window_lane(target.window_id, || {
                            if same_lifetime_in(c, id, Some(initial))
                                && reopened_can_return(target, tok)
                                && c.displays.get(id).is_some_and(|d| {
                                    !d.is_handing_over(target.window_id)
                                        && d.record_serial(target.window_id) == claimed_serial
                                })
                                && windows::confirmed_on_user_display(target)
                                && reopened_can_return(target, tok)
                            {
                                keep_reopened_with_user(c, id, target);
                                cx.notify();
                                true
                            } else {
                                false
                            }
                        })
                        .unwrap_or(false)
                    });
                if !kept {
                    release_user_took_claim(
                        core,
                        id,
                        initial,
                        target,
                        tok,
                        claimed_serial,
                        &moved_stale,
                        cx,
                    )
                    .await;
                }
                return Err(ControlError::failed(REOPEN_USER_TAKEN_MSG));
            }
        }
        let place_res = if let Some(tok) = reopen_token {
            place_once_for_lifetime(
                core,
                target,
                id,
                Some(initial),
                None,
                None,
                None,
                claimed_serial,
                None,
                ReopenCheck::Token(tok),
                cx,
            )
            .await
        } else {
            place(target, id, cx).await
        };
        if let Err(e) = place_res {
            if reopen_token.is_some() && e == REOPEN_USER_TAKEN_MSG {
                return Err(ControlError::failed(e));
            }
            last_error = Some(e);
        }
        cx.background_executor()
            .timer(Duration::from_millis(look))
            .await;
        if !held(target, id, cx).await {
            continue;
        }
        let on_display = move || {
            windows::on_display(id)
                .into_iter()
                .find(|w| w.target == target)
        };
        if let Some(placed) = off(cx, on_display).await {
            let still_owned = move || {
                claimed_serial.is_none_or(|ser| {
                    windows::has_record_serial(id, initial.1, target.window_id, ser, None)
                }) && reopen_token.is_none_or(|tok| reopened_can_return(target, tok))
            };
            if !still_owned() {
                if reopen_token.is_some() {
                    return Err(ControlError::failed(
                        "the window's ownership changed before reopen settled",
                    ));
                }
                return Ok(placed);
            }
            if aerospace_takes {
                guard_placed_with(core, target, id, None, None, reopen_token, cx);
            }
            // The new app's window takes the keys, not the last one clicked,
            // only while this display still owns the window (rechecked inside
            // the input worker after App Turn acquisition) (#413).
            if still_owned() {
                let forwarder = core.update(cx, |c, _| c.forwarder(id));
                forwarder.focus_if(target, still_owned).await;
            }
            // A window bigger than the display gets pulled inside only while
            // this display still owns it, gated inside the move lane (#413).
            let moved = if still_owned() {
                cx.background_executor()
                    .spawn(async move { windows::keep_inside_window_if(id, target, still_owned) })
                    .await
            } else {
                false
            };
            let settled = if moved && let Some(kept) = off(cx, on_display).await {
                kept
            } else {
                placed
            };
            // Ownership may change while focus or the resize awaited: the
            // worker then cancels them, and a reopen must not report
            // success for a window that is no longer this display's (#413).
            if reopen_token.is_some() && !still_owned() {
                return Err(ControlError::failed(
                    "the window's ownership changed before reopen settled",
                ));
            }
            return Ok(settled);
        }
    }
    if let Some(tok) = reopen_token {
        let user_took = off(cx, move || reopened_user_took_for(target, Some(tok))).await;
        let physically_on_id = off(cx, move || windows::physically_on_display(id, target)).await;
        if user_took {
            let off_id = off(cx, move || {
                windows::return_reopened_if(target, id, || {
                    reopened_can_return(target, tok)
                        && claimed_serial.is_none_or(|ser| {
                            windows::has_record_serial(id, initial.1, target.window_id, ser, None)
                        })
                })
            })
            .await;
            let kept = off_id
                && core.update(cx, |c, cx| {
                    windows::try_in_window_lane(target.window_id, || {
                        if same_lifetime_in(c, id, Some(initial))
                            && reopened_can_return(target, tok)
                            && c.displays.get(id).is_some_and(|d| {
                                !d.is_handing_over(target.window_id)
                                    && d.record_serial(target.window_id) == claimed_serial
                            })
                            && windows::confirmed_on_user_display(target)
                            && reopened_can_return(target, tok)
                        {
                            keep_reopened_with_user(c, id, target);
                            cx.notify();
                            true
                        } else {
                            false
                        }
                    })
                    .unwrap_or(false)
                });
            if !kept {
                release_user_took_claim(
                    core,
                    id,
                    initial,
                    target,
                    tok,
                    claimed_serial,
                    &moved_stale,
                    cx,
                )
                .await;
            }
            return Err(ControlError::failed(REOPEN_USER_TAKEN_MSG));
        }
        if !physically_on_id {
            core.update(cx, |c, cx| {
                // The records the claim took over go back as they were.
                release_reopen_claim(
                    c,
                    id,
                    initial,
                    target.window_id,
                    claimed_serial,
                    &moved_stale,
                );
                cx.notify();
            });
        }
        return Err(ControlError::failed(format!(
            "the window opened but could not be placed on the display; {}",
            last_error.unwrap_or_else(|| "the app or window manager kept it elsewhere".into())
        )));
    }
    // Left where it opened, it would sit on the user's screen.
    let minimized = cx
        .background_executor()
        .spawn(async move { ax::minimize(target) })
        .await;
    Err(ControlError::failed(format!(
        "the window opened but could not be placed on the display{}; {}",
        last_error.map(|e| format!(": {e}")).unwrap_or_default(),
        if minimized {
            "it was minimized so it stays off the user's screen"
        } else {
            "it may be on the user's screen"
        }
    )))
}

/// Whether `target` has closed, and with `Follow::App` another window of
/// its app then: one no display has, the newest first.
async fn replacement(
    core: &Entity<Core>,
    target: WindowTarget,
    follow: Follow,
    cx: &mut AsyncApp,
) -> (bool, Option<WindowTarget>) {
    let claimed: std::collections::HashSet<u32> = core.read_with(cx, |c, _| {
        c.displays
            .list
            .iter()
            .flat_map(|d| d.records.keys().copied())
            .collect()
    });
    cx.background_executor()
        .spawn(async move {
            let all = windows::all();
            if all.iter().any(|w| w.target == target) || ax::window_element(target).is_some() {
                return (false, None);
            }
            if follow == Follow::Exact {
                return (true, None);
            }
            let other = all
                .into_iter()
                .filter(|w| {
                    w.target.pid == target.pid
                        && w.layer == 0
                        && !claimed.contains(&w.target.window_id)
                })
                .map(|w| w.target)
                .max_by_key(|t| t.window_id);
            (true, other)
        })
        .await
}

/// Watch a window just placed for 3 s more, and place it again if it leaves
/// the display. AeroSpace files a window that opened on the user's screen in
/// their workspace, and a layout pass that began before the window moved
/// puts it back there, a second or more later when the pass is slow. Nothing
/// moves it again after that, so it would stay on the user's screen. Stops
/// once the user takes the window back.
#[allow(clippy::too_many_arguments)]
fn guard_placed_with(
    core: &Entity<Core>,
    target: WindowTarget,
    id: DisplayId,
    move_auth: Option<MoveAuth>,
    request_seq: Option<u64>,
    reopen_token: Option<u64>,
    cx: &mut AsyncApp,
) {
    let Some((initial, expected_serial)) = core.read_with(cx, |c, _| {
        c.displays
            .get(id)
            .filter(|d| d.is_live())
            .map(|d| ((d.kind, d.lifetime), d.record_serial(target.window_id)))
    }) else {
        return;
    };
    let core = core.clone();
    cx.spawn(async move |cx: &mut AsyncApp| {
        let still_ours = |c: &Core| {
            request_seq.is_none_or(|s| c.is_current_window_request(id, s))
                && c.displays.get(id).is_some_and(|d| {
                    (d.kind, d.lifetime) == initial
                        && d.is_live()
                        && !d.takeover
                        && !d.is_handing_over(target.window_id)
                        && d.records.contains_key(&target.window_id)
                        && d.record_serial(target.window_id) == expected_serial
                        && !d.returned.contains(&target.window_id)
                })
                && reopen_token.is_none_or(|tok| reopened_can_return(target, tok))
        };
        // 3 s of looking, not counting while displays change, up to 10 s.
        let mut looks = 0;
        for _ in 0..40 {
            if looks == 12 {
                return;
            }
            cx.background_executor()
                .timer(Duration::from_millis(250))
                .await;
            // While another display comes or goes, this one moves and its
            // windows follow a moment apart: the window only seems to have
            // left. Putting it back then would put it on another display.
            if cg::displays_changed_within(Duration::from_millis(1000)) {
                continue;
            }
            looks += 1;
            // Ended, replaced, taken back by the user, superseded by a newer
            // placement/Hand Over, or closed: no longer ours to keep. Check
            // display record ownership FIRST before touching reopen state (#413).
            let (same_live_recorded, in_takeover) = core.read_with(cx, |c, _| {
                if request_seq.is_some_and(|s| !c.is_current_window_request(id, s)) {
                    return (false, false);
                }
                c.displays.get(id).map_or((false, false), |d| {
                    let live = (d.kind, d.lifetime) == initial
                        && d.is_live()
                        && !d.is_handing_over(target.window_id)
                        && d.records.contains_key(&target.window_id)
                        && d.record_serial(target.window_id) == expected_serial
                        && !d.returned.contains(&target.window_id);
                    let live =
                        live && reopen_token.is_none_or(|tok| reopened_can_return(target, tok));
                    (live, d.takeover)
                })
            });
            if !same_live_recorded {
                return;
            }
            // Match both numeric window ID AND PID so a recycled window ID
            // belonging to another process is never mistaken for `target` (#413).
            let (on_screen_found, exists_anywhere) = off(cx, move || {
                let found = windows::find(target.window_id).is_some_and(|w| w.target == target);
                let anywhere = found
                    || cg::listed(target.window_id).is_some_and(|w| w.pid == target.pid)
                    || cg::all_windows().iter().any(|w| w.target == target);
                (found, anywhere)
            })
            .await;
            if !on_screen_found {
                if !exists_anywhere {
                    if let Some(tok) = reopen_token {
                        forget_reopened_if_token(target, tok);
                    } else {
                        forget_reopened_for_pid(target);
                    }
                }
                return;
            }
            if in_takeover || crate::mac::input::viewer_watching_window(target.window_id) {
                continue;
            }
            // Displays move as others come and go, and their windows a
            // moment apart, so a window may seem to sit on the display next
            // door. Only one on the user's screen has really left.
            // AeroSpace that tiles agent displays may still hide it there.
            let (on_virtual, aerospace_tiles) = off(cx, move || {
                (
                    windows::physical_display_of(target).is_some(),
                    !crate::mac::aerospace::ignores_now()
                        && crate::mac::aerospace::AeroSpace::current().is_some(),
                )
            })
            .await;
            if on_virtual && !aerospace_tiles {
                continue;
            }
            if !held(target, id, cx).await {
                if !core.read_with(cx, |c, _| still_ours(c)) {
                    continue;
                }
                let Some(now) = off(cx, move || {
                    windows::find(target.window_id)
                        .filter(|w| w.target == target)
                        .map(|w| (w.app, w.bounds))
                })
                .await
                else {
                    return;
                };
                if !core.read_with(cx, |c, _| still_ours(c)) {
                    continue;
                }
                if let Some(ref auth) = move_auth {
                    let auth = auth.clone();
                    let allowed = off(cx, move || auth.allowed_now(target.window_id)).await;
                    if !allowed {
                        return;
                    }
                    if !core.read_with(cx, |c, _| still_ours(c)) {
                        continue;
                    }
                }
                // A reopened window the user has since activated or used stays
                // with them, and stops being this display's — checking live
                // location and committing `keep_reopened_with_user` atomically
                // while holding both `Core` and the per-window lane lock (#413).
                if let Some(tok) = reopen_token
                    && off(cx, move || reopened_user_took_for(target, Some(tok))).await
                {
                    let committed = core.update(cx, |c, cx| {
                        windows::try_in_window_lane(target.window_id, || {
                            if still_ours(c)
                                && windows::confirmed_on_user_display(target)
                                && still_ours(c)
                            {
                                keep_reopened_with_user(c, id, target);
                                cx.notify();
                                true
                            } else {
                                false
                            }
                        })
                        .unwrap_or(false)
                    });
                    if committed {
                        log::info!(
                            "window {} left display {id} after placing; the user has used its app since the reopen, so it stays with them",
                            target.window_id,
                        );
                        return;
                    }
                    continue;
                }
                log::info!(
                    "window {} left display {id} after placing, for {now:?}; placing again",
                    target.window_id,
                );
                let placed = place_once_for_lifetime(
                    &core,
                    target,
                    id,
                    Some(initial),
                    move_auth.clone(),
                    None,
                    request_seq,
                    expected_serial,
                    None,
                    reopen_token
                        .map(ReopenCheck::Token)
                        .unwrap_or(ReopenCheck::None),
                    cx,
                )
                .await;
                if placed.is_err()
                    && let Some(tok) = reopen_token
                    && off(cx, move || {
                        !reopened_can_return(target, tok)
                            || reopened_user_took_for(target, Some(tok))
                    })
                    .await
                {
                    return;
                }
            }
        }
    })
    .detach();
}

/// Wait for the display to stop changing after an action, then bring back
/// any window the action grew past the display's edges.
async fn settle_display(core: &Entity<Core>, id: DisplayId, size: (f64, f64), cx: &mut AsyncApp) {
    if is_user_display(core, id, cx) {
        // Never adopt or move windows on the user's physical display.
        cx.background_executor()
            .timer(Duration::from_millis(120))
            .await;
        return;
    }
    wait_until_still(id, size, cx).await;
    adopt_opened(core, id, cx).await;
    let moved = cx
        .background_executor()
        .spawn(async move { windows::keep_inside(id) })
        .await;
    if moved {
        wait_until_still(id, size, cx).await;
    }
    // Some apps resize after the display looked still: Calculator takes
    // over 300 ms to switch to Scientific. Look again a little later.
    let core = core.clone();
    // The action this settle follows: its last look below is its own.
    let action = BEFORE.with(|b| b.borrow().get(&id).map(|a| a.scan.acted()));
    cx.spawn(async move |cx: &mut AsyncApp| {
        let mut looked = Instant::now();
        for wait in [400, 800] {
            cx.background_executor()
                .timer(Duration::from_millis(wait))
                .await;
            looked = Instant::now();
            adopt_opened(&core, id, cx).await;
            cx.background_executor()
                .spawn(async move { windows::keep_inside(id) })
                .await;
        }
        // A window the action opens up to ADR 0007's 3 s after it is the
        // agent's too, as an image viewer that loads first (#342): look
        // once more a moment after that time ends, once the window has
        // had time to finish showing.
        // Only a window seen by that time may go. The action's readings
        // say which were (`read_windows`): they run off the main thread
        // from the action on, so neither this settle's waits nor a display
        // change that keeps this thread busy, and makes the app show its
        // window late, loses one. Each look takes them in.
        let Some(at) = action else { return };
        let Some(last) = BEFORE.with(|b| {
            let mut b = b.borrow_mut();
            let a = b.get_mut(&id).filter(|a| a.scan.acted() == at)?;
            a.scan.last_look(looked)
        }) else {
            return;
        };
        cx.background_executor()
            .timer(last.saturating_duration_since(Instant::now()))
            .await;
        // A later action has its own settle and its own last look.
        if same_action(id, at) {
            adopt_opened(&core, id, cx).await;
        }
    })
    .detach();
}

/// Wait until the display stops changing after an action, so the
/// screenshot shows its result: no new frame for 120 ms, after the first
/// change, or 500 ms with none; at most 1.5 s.
/// While agents act, the display streams at 30 fps at thumbnail size, and
/// ScreenCaptureKit only delivers a frame when something changed.
/// The small stream that counts a display's changes, at the size it runs.
fn change_pixels(size: (f64, f64)) -> (u32, u32) {
    (416, (416.0 * size.1 / size.0) as u32)
}

/// Before an action: have the display's changes counted, so the stream is
/// running by the time the screenshot after it waits for the display to
/// settle. A stream started only then misses changes while it starts.
/// Keeps `"agent-warm"` subscribed for 30 s so the capture stream stays warm
/// without leaving CPU luma counting (`"agent"`) on between settles.
fn watch_for_changes(core: &Entity<Core>, id: DisplayId, cx: &mut AsyncApp) {
    let Some(streams) = crate::ui::stream::global() else {
        return;
    };
    let size = core
        .read_with(cx, |c, _| c.displays.get(id).map(|d| (d.width, d.height)))
        .unwrap_or(DEFAULT_SIZE);
    let px = change_pixels(size);
    streams.update(cx, |s, cx| {
        s.want(id, "agent-warm", 30, px, cx);
        s.want(id, "agent", 30, px, cx);
    });
    let at = Instant::now();
    ACTION_BASE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id, at);
    AGENT_COUNT_AT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id, at);
    // Safety valve if an action is sent without a follow-up `wait_until_still`
    // (for example, direct control-socket `click`): stop CPU luma scanning
    // after 2 s once no settle wait or in-flight press check holds counting,
    // while keeping `"agent-warm"` alive for 30 s.
    let streams_weak = streams.downgrade();
    cx.spawn(async move |cx: &mut AsyncApp| {
        loop {
            cx.background_executor().timer(Duration::from_secs(2)).await;
            let still_same = AGENT_COUNT_AT
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&id)
                .copied()
                == Some(at);
            match safety_timer_step(still_same, count_holds(id)) {
                SafetyTimerStep::Superseded => break,
                SafetyTimerStep::KeepWaiting => continue,
                SafetyTimerStep::StopCounting => {
                    AGENT_COUNT_AT
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&id);
                    let _ = streams_weak.update(cx, |s, cx| s.want(id, "agent", 0, (0, 0), cx));
                    break;
                }
            }
        }
    })
    .detach();
    keep_counting(id, cx);
}

/// Process-wide RAII hold that keeps `"agent"` luma change counting active on
/// `id` while a settle wait or an in-flight `shared_app::Watcher` press check
/// runs, so `watch_for_changes`'s 2 s safety timer does not drop the display
/// signal if `AXPress` blocks for more than 2 s. Safe to create and drop on
/// different threads.
pub(super) struct ChangeCountHold {
    id: DisplayId,
}

impl Drop for ChangeCountHold {
    fn drop(&mut self) {
        let mut map = AGENT_COUNT_HOLDS.lock().unwrap_or_else(|e| e.into_inner());
        let next = map.get(&self.id).copied().unwrap_or(1).saturating_sub(1);
        if next == 0 {
            map.remove(&self.id);
        } else {
            map.insert(self.id, next);
        }
    }
}

pub(super) fn hold_change_counting(id: DisplayId) -> ChangeCountHold {
    let mut map = AGENT_COUNT_HOLDS.lock().unwrap_or_else(|e| e.into_inner());
    *map.entry(id).or_default() += 1;
    ChangeCountHold { id }
}

fn count_holds(id: DisplayId) -> usize {
    AGENT_COUNT_HOLDS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&id)
        .copied()
        .unwrap_or(0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SafetyTimerStep {
    Superseded,
    KeepWaiting,
    StopCounting,
}

fn safety_timer_step(still_same: bool, holds: usize) -> SafetyTimerStep {
    if !still_same {
        SafetyTimerStep::Superseded
    } else if holds > 0 {
        SafetyTimerStep::KeepWaiting
    } else {
        SafetyTimerStep::StopCounting
    }
}

/// Keep the display's capture stream warm for 30 s without holding `"agent"`
/// CPU luma counting active between settles.
fn keep_counting(id: DisplayId, cx: &mut AsyncApp) {
    let Some(streams) = crate::ui::stream::global() else {
        return;
    };
    let wanted = Instant::now();
    AGENT_ACTIVE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id, wanted);
    let streams = streams.downgrade();
    cx.spawn(async move |cx: &mut AsyncApp| {
        cx.background_executor()
            .timer(Duration::from_secs(30))
            .await;
        let mut active = AGENT_ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        if active.get(&id).copied() == Some(wanted) {
            active.remove(&id);
            drop(active);
            let _ = streams.update(cx, |s, cx| s.want(id, "agent-warm", 0, (0, 0), cx));
        }
    })
    .detach();
}

async fn wait_until_still(id: DisplayId, size: (f64, f64), cx: &mut AsyncApp) {
    let Some(streams) = crate::ui::stream::global() else {
        cx.background_executor()
            .timer(Duration::from_millis(350))
            .await;
        return;
    };
    let px = change_pixels(size);
    let latest = streams.update(cx, |s, cx| {
        s.want(id, "agent-warm", 30, px, cx);
        s.want(id, "agent", 30, px, cx);
        s.latest(id)
    });
    let hold = hold_change_counting(id);
    let start = Instant::now();
    // The stream has been counting since the action, so no change after it
    // is lost to a stream still starting. An app may draw what an action
    // did a moment after its first change, as a page that turns red 400 ms
    // after a click whose counter updates at once (issue #16): so whatever
    // changed, the wait lasts half a second from the action, then until
    // the display has been still for 120 ms.
    let since = ACTION_BASE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&id)
        .filter(|at| at.elapsed() < Duration::from_secs(5))
        .unwrap_or(start);
    // Watch `Latest::changes` off the main thread instead of hopping onto the
    // UI thread every 30 ms. Uses the executor's timer so no worker thread blocks.
    let bg = cx.background_executor().clone();
    cx.background_executor()
        .spawn(async move {
            let read_changes = || {
                latest
                    .as_ref()
                    .map(|l| l.changes.load(std::sync::atomic::Ordering::Relaxed))
            };
            let mut last = read_changes();
            let mut quiet_since = start;
            while start.elapsed() < Duration::from_millis(1500) {
                let now = read_changes();
                if now != last {
                    last = now;
                    quiet_since = Instant::now();
                } else if quiet_since.elapsed() >= Duration::from_millis(120)
                    && since.elapsed() >= Duration::from_millis(500)
                {
                    break;
                }
                bg.timer(Duration::from_millis(30)).await;
            }
        })
        .await;
    drop(hold);
    if count_holds(id) == 0 {
        AGENT_COUNT_AT
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id);
        streams.update(cx, |s, cx| s.want(id, "agent", 0, (0, 0), cx));
    }
    keep_counting(id, cx);
}

/// act_on_element's press on an element that lists no AXPress (#219).
const UNLISTED_PRESS_NOTE: &str = "The element lists no accessibility press, as a page element in Dia doesn't, so the press went in as a background click at its center. Take a screenshot to see what it did.";

/// What an agent hears after pressing a menu item of an app built on VS
/// Code, such as Cursor: with the terminal focused, Edit > Find opened the
/// terminal's find box (`cargo e2e cursormenu`).
const VS_CODE_MENU_NOTE: &str = "This app is built on VS Code. It ran this menu item as the item's keyboard shortcut in whatever has focus, not as the menu's own command, because Electron reports a menu item pressed through accessibility as its shortcut. With the terminal, a panel or an input box focused, the result can differ: Edit > Find opened the terminal's find box. Check the window. To run the command itself, open the Command Palette with key cmd+shift+p, type the command's name and press Return.";

/// What an agent hears after pressing an Electron app's menu item.
const ELECTRON_MENU_NOTE: &str = "This is an Electron app. Electron reports a menu item pressed through accessibility to the app as its keyboard shortcut (event.triggeredByAccelerator is true), and some apps ignore shortcuts while a text field has focus. If the window shows no change, press the item again with real_input: true: once the user allows it, Agent Screen chooses it with a real click on the display's menu bar. Or move focus out of the text field, with a click on an empty part of the window, then press it again.";

/// Process-wide change-counting state per display (not `thread_local!`, so
/// holds created or dropped on background threads stay visible to main-thread
/// timers without count drift).
static AGENT_ACTIVE: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<DisplayId, Instant>>,
> = std::sync::LazyLock::new(Default::default);
static ACTION_BASE: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<DisplayId, Instant>>,
> = std::sync::LazyLock::new(Default::default);
static AGENT_COUNT_AT: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<DisplayId, Instant>>,
> = std::sync::LazyLock::new(Default::default);
static AGENT_COUNT_HOLDS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<DisplayId, usize>>,
> = std::sync::LazyLock::new(Default::default);

/// Screenshot pixels per display point: below 1 on displays whose
/// screenshot is scaled down.
fn display_scale(core: &Entity<Core>, id: DisplayId, cx: &mut AsyncApp) -> f64 {
    shot_scale(display_size(core, id, cx))
}

/// A window's bounds, in display points, as screenshot pixels: the space
/// the computer tool clicks in.
fn in_shot(mut window: Value, scale: f64) -> Value {
    for key in ["x", "y", "width", "height"] {
        if let Some(n) = window[key].as_f64() {
            window[key] = json!((n * scale).round() as i64);
        }
    }
    window
}

/// Where an agent's keys go: posted to the app, or, when it is the user's
/// front app with their window focused, beside that window (#110).
enum Gate {
    Post,
    Beside(Beside),
}

async fn keys_gate(
    core: &Entity<Core>,
    id: DisplayId,
    forwarder: &crate::mac::input::Forwarder,
    within: Rect,
    cx: &mut AsyncApp,
) -> Result<Gate, ControlError> {
    if forwarder.agent_stopped() {
        return Err(stopped_input(id, "the keys", false));
    }
    let Some(target) = forwarder.keys_target(within).await else {
        if forwarder.agent_stopped() {
            return Err(stopped_input(id, "the keys", false));
        }
        // Another display's App Turn kept the lookup out (ADR 0030).
        return Err(app_busy(core, forwarder, cx)
            .await
            .unwrap_or_else(no_keyboard_target));
    };
    if forwarder.agent_stopped() {
        return Err(stopped_input(id, "the keys", false));
    }
    let front = shared_app::front(target, cx).await;
    if forwarder.agent_stopped() {
        return Err(stopped_input(id, "the keys", false));
    }
    match front {
        // In front with the agent's window focused, as when an app it
        // started activates itself, keys go to that window: fine.
        (Front::No | Front::TargetFocused, _) => Ok(Gate::Post),
        (Front::OtherFocused, Some(focused)) => Ok(Gate::Beside(Beside { target, focused })),
        _ => {
            let name = windows::find(target.window_id).map_or_else(|| "that app".into(), |w| w.app);
            Err(shared_app::unknown_focus(target, &name))
        }
    }
}

/// Keys that go out only as posted events, as a held key or the input
/// method's: refused beside the user's window.
async fn keys_allowed(
    core: &Entity<Core>,
    id: DisplayId,
    forwarder: &crate::mac::input::Forwarder,
    within: Rect,
    cx: &mut AsyncApp,
) -> Result<(), ControlError> {
    match keys_gate(core, id, forwarder, within, cx).await? {
        Gate::Post => Ok(()),
        Gate::Beside(beside) => Err(shared_app::refusal(beside, "the keys")),
    }
}

fn forwarder_stopped(core: &Entity<Core>, id: DisplayId, cx: &mut AsyncApp) -> bool {
    core.update(cx, |c, _| c.forwarder(id)).agent_stopped()
}

/// Keys through the user's input method (ADR 0008). The display says the
/// agent has the user's keyboard while the keys go in, and the Red Glow and
/// the Input Bar show on the user's screens: without the glow, no key goes.
async fn through_input_method(
    core: &Entity<Core>,
    id: DisplayId,
    keys: Vec<KeyChord>,
    source: Option<String>,
    cx: &mut AsyncApp,
) -> Result<Params, ControlError> {
    let forwarder = core.update(cx, |c, _| c.forwarder(id));
    let bounds = cg::display_bounds(id);
    keys_allowed(core, id, &forwarder, bounds, cx).await?;
    let Some(target) = forwarder.keys_target(bounds).await else {
        if forwarder.agent_stopped() {
            forwarder.keys_done().await;
            return Err(stopped_input(id, "the keys", false));
        }
        // Busy first: every forwarder job, `keys_done` too, clears it.
        let busy = app_busy(core, &forwarder, cx).await;
        forwarder.keys_done().await;
        return Err(busy.unwrap_or_else(no_keyboard_target));
    };
    // The target first: a Protected App keeps Ask's rules, ADR 0008's 2 s
    // of quiet included, in every mode (ADR 0025).
    let bundle = off(cx, move || app::bundle_id(target.pid)).await;
    let protected = core.read_with(cx, |c, _| c.autonomy.protected(bundle.as_deref()));
    let mode = autonomy::for_target(crate::autonomy::mode(), protected);
    // In Auto the borrow waits up to `BORROW_WAIT_MS` for 2 s of quiet and
    // no composition, then runs (ADR 0025); in Ask it fails at once, as
    // ADR 0008 says.
    if borrow_wait(mode, cx).await {
        // The wait took seconds: the display, its access and the target
        // again, so the keys don't go to a window taken back meanwhile.
        let gone = core.read_with(cx, |c, _| {
            c.displays
                .get(id)
                .is_none_or(|d| d.takeover || !d.is_live())
        });
        if gone {
            forwarder.keys_done().await;
            return Err(ControlError::takeover(format!(
                "the user took over display {id} or it ended while the keys waited for their hands to rest. Call wait_for_control to wait until they hand it back."
            )));
        }
        if let Err(refused) = keys_allowed(core, id, &forwarder, bounds, cx).await {
            forwarder.keys_done().await;
            return Err(refused);
        }
        if forwarder.keys_target(bounds).await != Some(target) {
            if forwarder.agent_stopped() {
                forwarder.keys_done().await;
                return Err(stopped_input(id, "the keys", false));
            }
            let busy = app_busy(core, &forwarder, cx).await;
            forwarder.keys_done().await;
            return Err(busy.unwrap_or_else(|| ControlError::failed(
                "the window that would take the keys changed while they waited for the user's hands to rest, so nothing was typed. Take a screenshot and try again",
            )));
        }
    }
    // The app's turn from here to the last key (ADR 0030), taken after
    // the wait for quiet hands so other sessions don't wait on it.
    let turn = match app_turn(core, id, target.pid, What::Keys, cx).await {
        Ok(turn) => turn,
        Err(busy) => {
            forwarder.keys_done().await;
            return Err(busy);
        }
    };
    if forwarder.keys_target(bounds).await != Some(target) {
        let was_stopped = forwarder.agent_stopped();
        forwarder.keys_done().await;
        if was_stopped {
            return Err(stopped_input(id, "the keys", false));
        }
        return Err(ControlError::failed(
            "the window that would take the keys changed while they waited for the app's turn, so nothing was typed. Take a screenshot and try again",
        ));
    }
    // The user may have changed the mode meanwhile.
    let mode = autonomy::for_target(crate::autonomy::mode(), protected);
    // Refused before the glow shows: no flash for a call that sends nothing.
    if let Err(why) = crate::mac::ime::may_borrow(keys.len(), mode) {
        forwarder.keys_done().await;
        return Err(ControlError::failed(why));
    }
    // Calls can overlap, and one that loses the session's input lock
    // returns while another types: each returns only its own borrow, so
    // the glow stays while any runs. The worker holds `borrow` until it
    // returns the keyboard, even if the display ends first. A Stop
    // pressed for a running borrow stays pressed.
    let (borrow, first) = crate::mac::ime::Borrow::start();
    core.update(cx, |c, cx| {
        if let Some(display) = c.displays.get_mut(id) {
            display.borrow_keyboard();
        }
        cx.notify();
    });
    let give_back = |core: &Entity<Core>, cx: &mut AsyncApp| {
        core.update(cx, |c, cx| {
            if let Some(display) = c.displays.get_mut(id) {
                display.return_keyboard();
            }
            cx.notify();
        })
    };
    if first {
        crate::mac::ime::clear_stop();
    }
    if !sync_glow(cx) {
        drop(borrow);
        give_back(core, cx);
        sync_glow(cx);
        if !forwarder.agent_stopped() {
            forwarder.keys_done().await;
        }
        return Err(ControlError::failed(
            "Agent Screen couldn't show the red glow on the user's screens, which must show while their keyboard is borrowed, so nothing was typed",
        ));
    }
    let total = keys.len();
    if forwarder.agent_stopped() {
        drop(borrow);
        drop(turn);
        give_back(core, cx);
        sync_glow(cx);
        return Err(stopped_input(id, "the keys", false));
    }
    let waker = forwarder.clone();
    let wake = move |extra_stop: std::sync::Arc<dyn Fn() -> bool + Send + Sync>| {
        if waker.agent_stopped() || extra_stop() {
            return;
        }
        if let Some(bounds) = cg::window_bounds(target.window_id) {
            futures::executor::block_on(waker.wake_now_if(target, bounds, extra_stop));
        }
    };
    let stop_ime = forwarder.clone();
    let typed = cx
        .background_executor()
        .spawn(async move {
            let typed = crate::mac::ime::type_keys(
                target,
                &keys,
                source.as_deref(),
                wake,
                mode,
                move || stop_ime.agent_stopped(),
            );
            drop(borrow);
            typed
        })
        .await;
    drop(turn);
    give_back(core, cx);
    sync_glow(cx);
    if !forwarder.agent_stopped()
        && !matches!(
            typed,
            Ok(crate::mac::ime::BorrowOutcome {
                typed: crate::mac::ime::Typed::Cancelled(_),
                ..
            })
        )
    {
        forwarder.keys_done().await;
    }
    match typed {
        Ok(crate::mac::ime::BorrowOutcome {
            typed: crate::mac::ime::Typed::Cancelled(0),
            ..
        }) => Err(stopped_input(id, "the keys", false)),
        Ok(crate::mac::ime::BorrowOutcome {
            typed: crate::mac::ime::Typed::Cancelled(sent),
            restored,
        }) => {
            let suffix = if restored {
                " and their app is in front again"
            } else {
                ""
            };
            Err(ControlError::takeover(format!(
                "the user took over display {id} after {sent} of {total} keys, so the input method stopped{suffix}. Call wait_for_control, then take a screenshot before you type the rest."
            )))
        }
        Ok(outcome) => match borrow_stopped(outcome, total) {
            None => {
                if forwarder.agent_stopped() {
                    let suffix = if outcome.restored {
                        " and their app is in front again"
                    } else {
                        ""
                    };
                    Err(ControlError::takeover(format!(
                        "the user took over display {id} as the {total} keys finished, so the input method stopped{suffix}. Call wait_for_control, then take a screenshot before continuing."
                    )))
                } else {
                    let mut params = Params::new();
                    if !outcome.restored {
                        params.insert(
                            "note".into(),
                            json!("all keys were sent, though the user's previous app couldn't be confirmed back in front"),
                        );
                    }
                    Ok(params)
                }
            }
            Some(why) => Err(ControlError::failed(why)),
        },
        Err(reason) => Err(ControlError::failed(reason)),
    }
}

/// What the agent is told when a Keyboard Borrow ended before its last
/// key, or None when every key went. Each reason says what happened: only
/// a touch of the user's is reported as one, and front restoration is
/// claimed only when confirmed.
fn borrow_stopped(outcome: crate::mac::ime::BorrowOutcome, total: usize) -> Option<String> {
    use crate::mac::ime::Typed;
    let front_user = if outcome.restored {
        "and their app is in front again"
    } else {
        "though their previous app couldn't be confirmed back in front"
    };
    let front_the_users = if outcome.restored {
        "and the user's app is in front again"
    } else {
        "though the user's previous app couldn't be confirmed back in front"
    };
    Some(match outcome.typed {
        Typed::All | Typed::Cancelled(_) => return None,
        Typed::Halted(sent) => format!(
            "the user pressed Stop after {sent} of {total} keys, so the input method stopped {front_user}. Take a screenshot, and don't send the rest unless they ask."
        ),
        Typed::Revoked(sent) => format!(
            "the Mac locked, slept, or switched sessions after {sent} of {total} keys, so the input method stopped {front_the_users}. Take a screenshot before retrying."
        ),
        Typed::ModeChanged(sent) => format!(
            "the user changed the Autonomy Mode after {sent} of {total} keys, so the input method stopped {front_user}. Take a screenshot before retrying."
        ),
        Typed::Stopped(sent) => format!(
            "the user touched the keyboard or pointer after {sent} of {total} keys, so the input method stopped {front_user}. Take a screenshot, then send the rest once they've stopped."
        ),
        Typed::ObserverLost(sent) => format!(
            "the input observer stopped watching after {sent} of {total} keys, so the input method stopped {front_the_users}. Take a screenshot before retrying."
        ),
        Typed::HoldLost(sent) => format!(
            "the armed hold stopped protecting the user's keys after {sent} of {total} keys, so the input method stopped {front_the_users}. Take a screenshot before retrying."
        ),
        Typed::TimeLimit(sent) => format!(
            "typing through the input method reached the time limit after {sent} of {total} keys, so the input method stopped {front_the_users}. Take a screenshot, then send the rest in a smaller batch."
        ),
        Typed::FocusLost(sent) => format!(
            "another app or window took keyboard focus after {sent} of {total} keys, so the input method stopped {front_the_users}. Take a screenshot before retrying."
        ),
        Typed::SecureInput(sent) => format!(
            "secure input turned on after {sent} of {total} keys, so the input method stopped {front_the_users}. Wait until password entry finishes before retrying."
        ),
    })
}

#[cfg(test)]
mod borrow_stopped_tests {
    use super::borrow_stopped;
    use crate::mac::ime::{BorrowOutcome, Typed};

    fn outcome(typed: Typed, restored: bool) -> BorrowOutcome {
        BorrowOutcome { typed, restored }
    }

    #[test]
    fn a_finished_borrow_reports_nothing() {
        assert_eq!(borrow_stopped(outcome(Typed::All, true), 250), None);
        assert_eq!(borrow_stopped(outcome(Typed::All, false), 250), None);
    }

    #[test]
    fn only_a_touch_is_reported_as_the_users() {
        let said = |typed| borrow_stopped(outcome(typed, true), 250).expect("it stopped");
        assert!(said(Typed::Stopped(245)).starts_with("the user touched the keyboard or pointer"));
        assert!(said(Typed::Halted(245)).starts_with("the user pressed Stop"));
        for (typed, begins) in [
            (
                Typed::Revoked(245),
                "the Mac locked, slept, or switched sessions",
            ),
            (
                Typed::ModeChanged(245),
                "the user changed the Autonomy Mode",
            ),
            (
                Typed::ObserverLost(245),
                "the input observer stopped watching",
            ),
            (
                Typed::HoldLost(245),
                "the armed hold stopped protecting the user's keys",
            ),
            (
                Typed::TimeLimit(245),
                "typing through the input method reached the time limit",
            ),
            (
                Typed::FocusLost(245),
                "another app or window took keyboard focus",
            ),
            (Typed::SecureInput(245), "secure input turned on"),
        ] {
            let said = said(typed);
            assert!(said.starts_with(begins), "{said}");
            assert!(!said.contains("touched"), "{said}");
            assert!(!said.contains("the user pressed"), "{said}");
        }
    }

    #[test]
    fn failed_handback_never_claims_front_is_restored() {
        for typed in [
            Typed::Halted(7),
            Typed::Revoked(7),
            Typed::ModeChanged(7),
            Typed::Stopped(7),
            Typed::ObserverLost(7),
            Typed::HoldLost(7),
            Typed::TimeLimit(7),
            Typed::FocusLost(7),
            Typed::SecureInput(7),
        ] {
            let ok = borrow_stopped(outcome(typed, true), 250).expect("stopped");
            assert!(ok.contains("in front again"), "{ok}");
            let failed = borrow_stopped(outcome(typed, false), 250).expect("stopped");
            assert!(!failed.contains("in front again"), "{failed}");
            assert!(
                failed.contains("couldn't be confirmed back in front"),
                "{failed}"
            );
        }
    }

    #[test]
    fn every_reason_counts_the_keys_and_reads_differently() {
        let all = [
            Typed::Halted(7),
            Typed::Revoked(7),
            Typed::ModeChanged(7),
            Typed::Stopped(7),
            Typed::ObserverLost(7),
            Typed::HoldLost(7),
            Typed::TimeLimit(7),
            Typed::FocusLost(7),
            Typed::SecureInput(7),
        ]
        .map(|typed| borrow_stopped(outcome(typed, true), 250).expect("it stopped"));
        for (n, said) in all.iter().enumerate() {
            assert!(said.contains("after 7 of 250 keys"), "{said}");
            assert!(all.iter().skip(n + 1).all(|other| other != said));
        }
    }
}

/// In Auto, wait for the hands to be quiet enough for a Keyboard Borrow,
/// at most `BORROW_WAIT_MS`. Ask and YOLO don't wait. Whether it waited.
async fn borrow_wait(mode: autonomy::Mode, cx: &mut AsyncApp) -> bool {
    use agent_screen_model::user_activity::{BORROW_WAIT_MS, WAITING_SAMPLE_MS};
    if mode != autonomy::Mode::Auto {
        return false;
    }
    let _waiting = crate::mac::activity::Waiting::start();
    let until = Instant::now() + Duration::from_millis(BORROW_WAIT_MS);
    loop {
        let hands = off(cx, crate::mac::activity::hands).await;
        let decision = autonomy::decide(
            mode,
            autonomy::Crossing::KeyboardBorrow,
            autonomy::Subject::default(),
            &hands,
        );
        if !matches!(decision, autonomy::Decision::WaitHands(_)) {
            return true;
        }
        if Instant::now() >= until {
            log::info!(
                "autonomy: a Keyboard Borrow waited {BORROW_WAIT_MS} ms for quiet: {decision:?}"
            );
            return true;
        }
        cx.background_executor()
            .timer(Duration::from_millis(WAITING_SAMPLE_MS))
            .await;
    }
}

/// Show the Red Glow as the facts now call for, at once. Whether every
/// user screen shows it; false without a UI.
pub(crate) fn sync_glow(cx: &mut AsyncApp) -> bool {
    crate::ui::shell::current()
        .and_then(|shell| shell.update(cx, |shell, cx| shell.sync_glow(cx)).ok())
        .unwrap_or(false)
}

/// Why keys found nowhere to go: another display's App Turn kept them out
/// (ADR 0030), their app's focused window was off the Agent Displays, so
/// they were refused (#120), or no window on the display takes keys.
async fn keys_refused(
    core: &Entity<Core>,
    forwarder: &crate::mac::input::Forwarder,
    id: DisplayId,
    cx: &mut AsyncApp,
) -> ControlError {
    if let Some(busy) = app_busy(core, forwarder, cx).await {
        return busy;
    }
    match forwarder.take_refused().await {
        Some(refused) => refused_error(&refused, id),
        None => no_keyboard_target(),
    }
}

/// The `app_busy` refusal for input another display's App Turn kept out
/// (ADR 0030), naming that display's session.
fn busy_error(c: &Core, busy: crate::mac::app_turn::Busy) -> ControlError {
    use crate::mac::app_turn::Busy;
    use agent_screen_model::app_turn::{busy_text, key_window_text};
    let label = |display: DisplayId| {
        c.displays
            .get(display)
            .map_or_else(|| "another Agent Display".to_string(), |d| d.label())
    };
    let app = |pid: i32| app::name(pid).unwrap_or_else(|| "the app".into());
    ControlError::app_busy(match busy {
        Busy::Turn { pid, holder, secs } => {
            busy_text(&label(holder.display), &app(pid), holder.what, secs)
        }
        Busy::KeyWindow { pid, holder } => key_window_text(&label(holder), &app(pid)),
    })
}

/// After a call that sent nothing: the `app_busy` refusal, when another
/// display's App Turn kept it out.
async fn app_busy(
    core: &Entity<Core>,
    forwarder: &crate::mac::input::Forwarder,
    cx: &mut AsyncApp,
) -> Option<ControlError> {
    let busy = forwarder.take_busy()?;
    Some(core.read_with(cx, |c, _| busy_error(c, busy)))
}

/// Display `id`'s App Turn at `pid` for one call (ADR 0030): waits for
/// another display's, then fails with `app_busy` and nothing sent.
async fn app_turn(
    core: &Entity<Core>,
    id: DisplayId,
    pid: i32,
    what: What,
    cx: &mut AsyncApp,
) -> Result<crate::mac::app_turn::Held, ControlError> {
    match off(cx, move || crate::mac::app_turn::hold(pid, id, what)).await {
        Ok(held) => Ok(held),
        Err(busy) => Err(core.read_with(cx, |c, _| busy_error(c, busy))),
    }
}

/// Display `id`'s App Turn at the app keys go to, for a whole `type` or
/// `key` call with its read-backs: its runs of keys share it.
async fn keys_turn(
    core: &Entity<Core>,
    id: DisplayId,
    forwarder: &crate::mac::input::Forwarder,
    bounds: Rect,
    cx: &mut AsyncApp,
) -> Result<Option<crate::mac::app_turn::Held>, ControlError> {
    let Some(pid) = forwarder.keys_app(bounds).await else {
        return Ok(None);
    };
    app_turn(core, id, pid, What::Keys, cx).await.map(Some)
}

fn refused_error(refused: &crate::mac::input::Refused, id: DisplayId) -> ControlError {
    let app = &refused.app;
    let focused = match &refused.window {
        Some(title) if !title.is_empty() => {
            format!("{app}'s focused window, {title:?}, is not on an Agent Display")
        }
        Some(_) => format!("{app}'s focused window is untitled and not on an Agent Display"),
        None => format!(
            "Accessibility could not say which window of {app} has focus, and {app} has a window that is not on an Agent Display"
        ),
    };
    ControlError::failed(format!(
        "{focused}, so keys posted to {app} could reach the user's window instead of yours on display {id}. Agent Screen refused the keys before sending any, and won't bring {app} to the front to fix that. Use act_on_element insert_text or set_value on the field, or click inside your window once and retry."
    ))
}

fn no_keyboard_target() -> ControlError {
    ControlError::not_found(
        "no window on the display can take keyboard input; launch an app or click a field first",
    )
}

/// For 30 s after a cold start, decide each new window of the app that the
/// catch didn't, by ADR 0007's rule (`new_window::watch`): one the app made
/// before it took observers, or while too busy to answer Accessibility, as
/// WeCom's main window, 3.4 s after its loading window, was. Without a kept
/// catch yet, it tries for one again. A window the app can't describe yet
/// waits, up to 60 s from the launch. `shown`: launch_app answered with a
/// window of the app. `launched_at`: when the cold start began.
#[allow(clippy::too_many_arguments)]
fn watch_cold_start(
    core: &Entity<Core>,
    id: DisplayId,
    pid: i32,
    mut seen: std::collections::HashSet<u32>,
    mut shown: bool,
    launched_at: Instant,
    screen: Option<String>,
    cx: &mut AsyncApp,
) {
    use agent_screen_model::new_window::{
        On, Role, Seen, Step, Tick, Watch, retries_catch, step, watch,
    };
    let core = core.clone();
    let bounds = cg::display_bounds(id);
    cx.spawn(async move |cx: &mut AsyncApp| {
        // Each window the app didn't describe yet: what was known as it
        // first showed, and when, so the user's input since counts.
        let mut first_seen: std::collections::HashMap<u32, (Seen, Instant)> = Default::default();
        for tick in 0u32.. {
            cx.background_executor()
                .timer(Duration::from_millis(150))
                .await;
            let started = takes_windows(&core, id, cx)
                && core.read_with(cx, |c, _| {
                    c.displays.get(id).is_some_and(|d| d.started.contains(&pid))
                });
            let hidden = off(cx, move || app::is_hidden(pid)).await;
            // Only asked when it would move the hidden app's windows.
            let theirs = hidden && !shown && {
                let users = core.update(cx, |c, _| users_windows(c, id));
                off(cx, move || {
                    ax::elements_attribute(&ax::application(pid), "AXWindows")
                        .iter()
                        .any(|w| ax::window_id(w).is_some_and(|w| users.contains(&w)))
                })
                .await
            };
            let now = step(Tick {
                elapsed: launched_at.elapsed(),
                started,
                hidden,
                shown,
                theirs,
                waiting: !first_seen.is_empty(),
            });
            match now {
                Step::Stop => return,
                Step::GiveUp => {
                    for window in first_seen.keys() {
                        log::info!(
                            "launch: pid {pid} never said what window {window} is; left where it is"
                        );
                    }
                    core.update(cx, |c, _| {
                        c.left_alone
                            .extend(first_seen.keys().map(|window| (id, *window)))
                    });
                    return;
                }
                // Its windows are listed nowhere: move them in, then show.
                Step::ShowHidden => {
                    off(cx, move || {
                        if ax::move_all_into(pid, bounds) > 0 {
                            app::unhide(pid);
                        }
                    })
                    .await;
                    continue;
                }
                Step::Skip => continue,
                Step::Look | Step::Resolve => {}
            }
            // No catch yet, as for an app that took no observers while it
            // started: try for one again now and then.
            let caught = |c: &Core| c.kept_catches.iter().any(|(_, k)| k.pid() == pid);
            if now == Step::Look && retries_catch(tick) && !core.read_with(cx, |c, _| caught(c)) {
                let catch = crate::mac::catch::Catch::start(pid, id, screen.clone(), None);
                keep_catch(&core, id, catch.await, cx);
            }
            let others: Vec<Rect> = core.read_with(cx, |c, _| {
                c.displays
                    .virtual_displays()
                    .filter(|d| d.id != id)
                    .map(|d| cg::display_bounds(d.id))
                    .collect()
            });
            let listed = seen.clone();
            let known = first_seen.clone();
            // Past the cold start, only the windows seen in it.
            let only_waiting = now == Step::Resolve;
            // Every window's facts first, then what each is: asking a busy
            // app takes up to 1 s a window.
            let late: Vec<(windows::Window, On, Seen, Instant, Role)> = off(cx, move || {
                let found: Vec<(windows::Window, On, Seen, Instant)> = windows::all()
                    .into_iter()
                    .filter(|w| {
                        let window = w.target.window_id;
                        w.target.pid == pid
                            && w.layer == 0
                            && !listed.contains(&window)
                            && (!only_waiting || known.contains_key(&window))
                    })
                    .map(|w| {
                        let mid = w.bounds.mid();
                        let on = if bounds.contains(mid) {
                            On::ThisDisplay
                        } else if others.iter().any(|d| d.contains(mid)) {
                            On::OtherDisplay
                        } else {
                            On::Elsewhere
                        };
                        let window = w.target.window_id;
                        let (facts, sighted) = known.get(&window).copied().unwrap_or_else(|| {
                            (
                                crate::mac::catch::seen(id, pid, bounds, Some(window)),
                                Instant::now(),
                            )
                        });
                        (w, on, facts, sighted)
                    })
                    .collect();
                found
                    .into_iter()
                    .map(|(w, on, facts, sighted)| {
                        let role = crate::mac::catch::role(w.target);
                        (w, on, facts, sighted, role)
                    })
                    .collect()
            })
            .await;
            shown |= !late.is_empty();
            for (window, on, facts, sighted, role) in late {
                let target = window.target;
                // Read right before deciding, as reading roles and settling
                // other windows take seconds: a window the user clicked
                // into since it showed isn't the agent's, and a taken-back
                // app is the user's.
                let user_since =
                    off(cx, move || crate::mac::catch::user_acted_since(pid, sighted)).await;
                let facts = facts.with_user_now(user_since);
                let decided = !still_agents(&core, id, target, cx);
                let verdict = watch(on, decided, role, facts);
                if verdict == Watch::Later {
                    first_seen.insert(target.window_id, (facts, sighted));
                    continue;
                }
                seen.insert(target.window_id);
                first_seen.remove(&target.window_id);
                if !decided && facts.ends_cold_start() {
                    crate::mac::catch::end_cold_start(id, pid);
                }
                match verdict {
                    Watch::Leave | Watch::Later => {}
                    // As the catch left it: placed and recorded the way
                    // launch_app places its window.
                    Watch::Record => {
                        let _ = settle(&core, target, id, cx).await;
                    }
                    Watch::Place => {
                        log::info!(
                            "launch: pid {pid} made window {} past its catch; the agent's ({facts:?})",
                            target.window_id
                        );
                        let _ = settle(&core, target, id, cx).await;
                    }
                    Watch::Theirs => {
                        log::info!(
                            "launch: pid {pid} made window {} past its catch while the user acted on it; theirs",
                            target.window_id
                        );
                        core.update(cx, |c, _| {
                            if let Some(d) = c.displays.get_mut(id) {
                                d.user_made.insert(target.window_id);
                            }
                        });
                    }
                    Watch::Undecided => {
                        log::info!(
                            "launch: pid {pid} made window {} past its catch ({facts:?}, {role:?}); left where it is",
                            target.window_id
                        );
                        core.update(cx, |c, _| c.left_alone.push((id, target.window_id)));
                    }
                }
            }
        }
    })
    .detach();
}

/// The windows of the display's apps that are the user's: made by them,
/// taken back, or left with them undecided.
fn users_windows(c: &mut Core, id: DisplayId) -> std::collections::HashSet<u32> {
    sync_user_made(c, id);
    let undecided = c
        .kept_catches
        .iter()
        .filter(|(display, _)| *display == id)
        .flat_map(|(_, k)| k.undecided());
    let left = c
        .left_alone
        .iter()
        .filter(|(display, _)| *display == id)
        .map(|(_, w)| *w);
    let mut theirs: std::collections::HashSet<u32> = undecided.chain(left).collect();
    if let Some(d) = c.displays.get(id) {
        theirs.extend(d.user_made.iter().chain(&d.returned).copied());
    }
    theirs
}

/// The display still exists and has not ended, so windows may go onto it.
fn takes_windows(core: &Entity<Core>, id: DisplayId, cx: &mut AsyncApp) -> bool {
    core.read_with(cx, |c, _| c.displays.get(id).is_some_and(|d| !d.is_ended()))
}

// MARK: Input Queue

async fn input_queue_action(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    input_queue_action_as(core, connection, p, false, cx).await
}

/// `input_queue_action` for a call that already counts as one of its
/// request's waiters (`counted`): the real_input call that submitted it.
/// An agent's `input_queue wait` adds a waiter, and its timeout takes only
/// that one away (#342).
async fn input_queue_action_as(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    counted: bool,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let id = display(core, p, true, cx)?;
    let owner = core
        .read_with(cx, |c, _| c.input_queue.owner(id, connection))
        .map_err(ControlError::invalid)?;
    let request = p
        .int("requestId")
        .map(|id| {
            u64::try_from(id)
                .ok()
                .filter(|id| *id != 0)
                .ok_or_else(|| ControlError::invalid("requestId must be a positive integer"))
        })
        .transpose()?;
    // Checked before any change: done forgets results, so a request id
    // with it would fail after the session's requests were already gone.
    let action = Action::parse(
        &p.string("action").unwrap_or_else(|| "status".into()),
        request,
    )
    .map_err(ControlError::invalid)?;
    let purpose = super::turn::purpose_arg(p.0)?;
    let expect_secs = super::turn::expect_seconds_arg(p.0)?;
    let wait_for = match action {
        Action::Request => {
            let operation = p
                .string("operation")
                .ok_or_else(|| ControlError::invalid("operation is required"))?;
            let reason = p
                .string("reason")
                .ok_or_else(|| ControlError::invalid("reason is required"))?;
            Some(
                core.update(cx, |c, cx| {
                    let req = c
                        .input_queue
                        .submit(owner.clone(), operation, reason, None)?;
                    let (eff_purpose, eff_expect) =
                        resolve_queue_intent(c, id, purpose.as_deref(), expect_secs);
                    if eff_purpose.is_some() || eff_expect.is_some() {
                        c.input_queue
                            .set_intent(&owner, req, eff_purpose.as_deref(), eff_expect);
                    }
                    cx.notify();
                    Ok::<_, String>(req)
                })
                .map_err(ControlError::invalid)?,
            )
        }
        Action::Withdraw(request) => {
            core.update(cx, |c, cx| {
                let result = c.input_queue.withdraw(&owner, request);
                cx.notify();
                result
            })
            .map_err(ControlError::invalid)?;
            Some(request)
        }
        Action::Defer(request) => {
            let after = p
                .string("after")
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| ControlError::invalid("after peer label is required for defer"))?;
            core.update(cx, |c, cx| {
                let result = c
                    .input_queue
                    .defer_after(&c.displays, &owner, request, &after);
                cx.notify();
                result
            })
            .map_err(ControlError::invalid)?;
            Some(request)
        }
        Action::Done => {
            core.update(cx, |c, cx| {
                c.input_queue.done(&owner);
                cx.notify();
            });
            None
        }
        Action::Wait(request) => Some(request),
        Action::Status(request) => request,
    };
    if let Some(request) = wait_for {
        core.read_with(cx, |c, _| c.input_queue.request_for(&owner, request))
            .map_err(ControlError::invalid)?;
        if matches!(action, Action::Wait(_)) && (purpose.is_some() || expect_secs.is_some()) {
            core.update(cx, |c, cx| {
                if c.input_queue
                    .set_intent(&owner, request, purpose.as_deref(), expect_secs)
                {
                    cx.notify();
                }
            });
        }
    }
    // A front request runs once its app leaves the front, while a call
    // waits for it: this one.
    if let Action::Wait(request) = action
        && core.read_with(cx, |c, _| c.input_queue.front(request).is_some())
    {
        return super::front_queue::wait(core, connection, id, request, cx).await;
    }
    // A wait on a drag makes it runnable again: its result comes back here.
    // The call is one of the request's waiters until it leaves, however it
    // leaves (#342).
    let registered = match action {
        Action::Wait(request) if !counted => core.update(cx, |c, _| c.input_queue.attach(request)),
        // An internal caller's own submit counted it.
        Action::Wait(request) => core.read_with(cx, |c, _| c.input_queue.counts_submitter(request)),
        Action::Request => {
            wait_for.is_some_and(|r| core.read_with(cx, |c, _| c.input_queue.counts_submitter(r)))
        }
        _ => false,
    };
    let mut waiter = Waiter {
        core: core.downgrade(),
        cx: cx.clone(),
        request: wait_for.filter(|_| registered),
    };
    let waits = matches!(action, Action::Request | Action::Wait(_));
    let timeout = if waits {
        p.number("timeout").unwrap_or(60.0).clamp(0.0, 60.0)
    } else {
        0.0
    };
    let until = Instant::now() + Duration::from_secs_f64(timeout);
    let initial = core.read_with(cx, |c, _| c.displays.get(id).map(|d| (d.kind, d.lifetime)));
    loop {
        let state = core.update(cx, |c, cx| -> Result<(Value, bool), ControlError> {
            if !initial.is_some_and(|(_, lifetime)| c.displays.is_same_live_display(id, lifetime)) {
                return Err(ended_during_lifetime_in(c, id, initial));
            }
            if !c
                .input_queue
                .owner(id, connection)
                .is_ok_and(|current| current == owner)
            {
                return Err(ControlError::failed(
                    "the input request's display lifetime ended; any running drag is stopping. Inspect its result before retrying",
                ));
            }
            let changed = c.input_queue.tick();
            let paused = c.displays.get(id).is_some_and(|d| d.takeover);
            // One deadline decision, for leaving and for detaching. A
            // started loan must release its inputs before this call
            // returns, even if the deadline has passed.
            let expired = Instant::now() >= until;
            let mut registered = waiter.request.is_some();
            let keep = c
                .input_queue
                .wait_look(wait_for, waits, &mut registered, expired, paused);
            if !registered {
                waiter.request = None;
            }
            // After a detach, so a call that leaves reads what it left.
            let state = c
                .input_queue
                .status_with_queue(&c.displays, &owner, wait_for, paused);
            if changed {
                cx.notify();
            }
            Ok((state, keep))
        })?;
        let (state, waiting) = state;
        if !waiting {
            return Ok(state);
        }
        cx.background_executor()
            .timer(Duration::from_millis(250))
            .await;
    }
}

/// A call registered as one of an input request's waiters. Dropped before
/// it left, as when its connection closes or an error ends it, it gives up
/// its place on the next turn, so the request can't run after the call is
/// gone (#342).
struct Waiter {
    core: WeakEntity<Core>,
    cx: AsyncApp,
    request: Option<agent_screen_model::input_queue::RequestId>,
}

impl Drop for Waiter {
    fn drop(&mut self) {
        let Some(request) = self.request.take() else {
            return;
        };
        let core = self.core.clone();
        self.cx
            .spawn(async move |cx| {
                let _ = core.update(cx, |c, cx| {
                    c.input_queue.detach(request);
                    cx.notify();
                });
            })
            .detach();
    }
}

#[allow(clippy::too_many_arguments)]
async fn queued_drag(
    core: &Entity<Core>,
    connection: u64,
    id: DisplayId,
    path: ((f64, f64), Option<(f64, f64)>),
    modifiers: crate::keychord::Modifiers,
    why: &str,
    aimed: (Option<Aimed>, &Args<'_>),
    cx: &mut AsyncApp,
) -> Reply {
    let (from, to) = path;
    // A press aimed at a pop-up asks for the user's pointer only while
    // the pop-up is at its point, and the loan presses only then (#348).
    let (aim, p) = aimed;
    aimed_at(id, p, aim, from, cx).await?;
    let (target, frame, from_pid) = off(cx, move || crate::mac::input::real_drag_window_at(from))
        .await
        .ok_or_else(|| ControlError::not_found("no window at the drag's start"))?;
    // The window under the end may be another window of the display, as
    // when a file goes from Finder onto a web page (ADR 0013, "Drags
    // between windows").
    let (drop, drop_frame, to_pid) = match to {
        Some(to) => off(cx, move || crate::mac::input::real_drag_window_at(to))
            .await
            .ok_or_else(|| ControlError::not_found("no window at the drag's end"))?,
        None => (target, frame, from_pid),
    };
    let area = cg::display_bounds(id);
    let point = |p: (f64, f64)| ((p.0 - area.x).round() as i64, (p.1 - area.y).round() as i64);
    let reason = match to {
        Some(to) => format!(
            "Drag from {:?} to {:?} on this display",
            point(from),
            point(to)
        ),
        None => format!("Begin dragging at {:?} on this display", point(from)),
    };
    // A press held across calls would keep the user's button down while the
    // agent thinks, so only a whole drag runs; a press only asks.
    let plan = to.map(|to| crate::input_queue::Drag {
        target,
        frame,
        drop,
        drop_frame,
        from_pid,
        to_pid,
        area,
        from,
        to,
        flags: crate::mac::input::flags(modifiers).0,
        aim: aim.map(|aim| aim.window),
    });
    let operation = format!(
        "drag:{}:{from:?}:{to:?}:{}",
        target.window_id,
        modifier_bits(modifiers)
    );
    let purpose = super::turn::purpose_arg(p.0)?;
    let expect_secs = super::turn::expect_seconds_arg(p.0)?;
    let owner = core
        .read_with(cx, |c, _| c.input_queue.owner(id, connection))
        .map_err(ControlError::invalid)?;
    let request = core
        .update(cx, |c, cx| {
            let req = c.input_queue.submit(
                owner.clone(),
                operation,
                reason,
                plan.map(crate::input_queue::Plan::Drag),
            )?;
            let (eff_purpose, eff_expect) =
                resolve_queue_intent(c, id, purpose.as_deref(), expect_secs);
            if eff_purpose.is_some() || eff_expect.is_some() {
                c.input_queue
                    .set_intent(&owner, req, eff_purpose.as_deref(), eff_expect);
            }
            cx.notify();
            Ok::<_, String>(req)
        })
        .map_err(ControlError::invalid)?;
    let params = json!({ "displayId": id, "action": "wait", "requestId": request, "timeout": 60 });
    let state = input_queue_action_as(
        core,
        connection,
        &Args(params.as_object().expect("queue params")),
        true,
        cx,
    )
    .await?;
    let r = &state["requests"][0];
    match r["state"].as_str() {
        Some("completed") => {
            show_pointer(core, id, to.unwrap_or(from), false, cx);
            reply(json!({
                "route": "real_input",
                "requestId": request,
                "timing": r["timing"],
                "note": "The drag ran with the user's pointer, which stays on this display until the approval ends. Call input_queue done when you need no more drags with it: the pointer and the user's front app then come back at once, instead of 30 s after your last drag.",
            }))
        }
        // The pop-up at its start closed while the drag waited: nothing
        // was pressed.
        Some("stopped")
            if r["failure"].as_str() == Some(agent_screen_model::open_menu::AIM_GONE) =>
        {
            forget_shown(id);
            Err(popup_closed(id, p))
        }
        Some("stopped") if r["stopReason"] != "Replaced" && r["stopReason"] != "Withdrawn" => {
            Err(ControlError::failed(format!(
                "The drag with the user's pointer stopped partway ({}{}); the button was let go. Take a screenshot before retrying.{} Input queue status: {state}",
                r["stopReason"].as_str().unwrap_or("stopped"),
                r["failure"]
                    .as_str()
                    .map(|f| format!(": {f}"))
                    .unwrap_or_default(),
                interrupted_note(&state),
            )))
        }
        _ => Err(ControlError::input_pending(
            format!(
                "{why} No drag or press was sent. Input queue status: {state}. {}{}",
                mode_note(&state),
                if plan.is_some() {
                    "The drag runs with the user's pointer once they allow it and while your call waits: retry the same drag with real_input to wait again, or use input_queue to inspect or withdraw it."
                } else {
                    "A press held across calls can't use the user's pointer. Once they allow it, use left_click_drag with real_input for the whole drag."
                }
            ),
            state.get("queue").and_then(Value::as_array).cloned(),
        )),
    }
}

/// In Auto or YOLO, what an `input_pending` adds: the request asks no
/// card and runs once the user's hands rest, while a call waits on it.
fn mode_note(state: &Value) -> String {
    let mode = crate::autonomy::mode();
    let waiting = state["requests"][0]["waitingOn"].as_str();
    match waiting {
        Some("approval") | None => String::new(),
        // The call that waited on it timed out: nothing runs it now.
        Some(on @ "detached") if mode.acts() => format!(
            "The user's Autonomy Mode is {}: no card asks them, but your call stopped waiting (waitingOn: {on}), and the request runs only while a call waits on it: retry the same action or call input_queue wait. ",
            mode.as_str()
        ),
        Some(on) if mode.acts() => format!(
            "The user's Autonomy Mode is {}: no card asks them; the request runs once their hands rest (waitingOn: {on}), while the same call or input_queue wait waits. ",
            mode.as_str()
        ),
        _ => String::new(),
    }
}

/// A loan the user stopped in Auto: the next grant waits longer.
fn interrupted_note(state: &Value) -> &'static str {
    let stopped_by_user = state["requests"][0]["stopReason"].as_str() == Some("User");
    if stopped_by_user && crate::autonomy::mode() == autonomy::Mode::Auto {
        " The next attempt needs the user's hands at rest for 30 s."
    } else {
        ""
    }
}

fn real_click_button(button: Button) -> real_click::Button {
    match button {
        Button::Left => real_click::Button::Left,
        Button::Right => real_click::Button::Right,
        Button::Middle => real_click::Button::Middle,
    }
}

/// A click with the user's real pointer, once they allow it (ADR 0013,
/// "Clicks"). The agent asks after a background click visibly had no
/// effect; nothing goes out on the background route while the request is
/// outstanding, so the click never runs twice.
#[allow(clippy::too_many_arguments)]
async fn queued_click(
    core: &Entity<Core>,
    connection: u64,
    id: DisplayId,
    initial: Option<(crate::model::DisplayKind, u64)>,
    at: (f64, f64),
    click: real_click::Click,
    modifiers: crate::keychord::Modifiers,
    aim: Option<Aimed>,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Reply {
    // A click aimed at a pop-up asks for the user's pointer only while the
    // pop-up is at its point, and the loan clicks only then (#348).
    aimed_at(id, p, aim, at, cx).await?;
    let area = cg::display_bounds(id);
    let (x, y) = real_click::display_point(at, area);
    let hit = off(cx, move || {
        let on_disp = windows::on_display(id);
        let targets: Vec<WindowTarget> = on_disp.iter().map(|w| w.target).collect();
        let hit = crate::mac::input::real_click_at(at, &targets)?;
        let window = on_disp.into_iter().find(|w| w.target == hit.window)?;
        let frame = window.bounds.offset(area.x, area.y);
        Some((hit, frame, window.app, window.title))
    })
    .await;
    let Some((hit, frame, app, title)) = hit else {
        return Err(ControlError::not_found(format!(
            "no window of yours at ({x}, {y}) on display {id}, so no click was asked for"
        )));
    };
    let target = hit.window;
    let hit_frame = hit.menu.map_or(frame, |(_, mf)| mf);
    if !real_click::contained(at, area, hit_frame) {
        return Err(ControlError::invalid(
            "the window under that point reaches past your Agent Display, so its click can't use the user's pointer",
        ));
    }
    let ax_pid = hit.ax_pid;
    // What the agent aimed at, to compare just before the loan clicks: a
    // list can reorder while the user decides.
    let (region, look, element) = off(cx, move || {
        // Chromium and Electron publish their pages' elements only once
        // asked.
        if hit.menu.is_none() {
            crate::mac::ax::ensure_web_tree(target);
        }
        let (element, framed) =
            crate::mac::ax::target_at(ax_pid, at, std::time::Duration::from_secs(1), true);
        let region = real_click::look_region(at, area, hit_frame, framed);
        (region, crate::mac::screenshot::samples(id, region), element)
    })
    .await;
    log::info!(
        "input queue: a real click at ({x}, {y}) will compare element {element:?} and region {region:?}"
    );
    let look = look.map_err(|why| {
        ControlError::failed(format!(
            "Agent Screen could not capture what is under ({x}, {y}) to check it before the click ({why}). No click was asked for or sent; try again."
        ))
    })?;
    let app = if app.is_empty() {
        off(cx, move || app::name(target.pid))
            .await
            .unwrap_or_else(|| "the app".into())
    } else {
        app
    };
    let verb = match click.verb() {
        real_click::Verb::Click => "Click",
        real_click::Verb::DoubleClick => "Double-click",
        real_click::Verb::TripleClick => "Triple-click",
        real_click::Verb::RightClick => "Right-click",
        real_click::Verb::MiddleClick => "Middle-click",
    };
    let reason = format!("{verb} at ({x}, {y}) in {app} with the user's pointer");
    let plan = crate::input_queue::Click {
        target,
        frame,
        menu: hit.menu,
        ax_pid,
        area,
        at,
        click,
        flags: crate::mac::input::flags(modifiers).0,
        app,
        title: real_click::short_title(&title, 40),
        region,
        look,
        element: element.map(Box::new),
        asked_ms: 0,
        aim: aim.map(|aim| aim.window),
    };
    let operation = real_click::operation(target.window_id, at, click, modifier_bits(modifiers));
    let token = operation.clone();
    let purpose = super::turn::purpose_arg(p.0)?;
    let expect_secs = super::turn::expect_seconds_arg(p.0)?;
    let (owner, request) = core.update(cx, |c, cx| {
        if !initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt)) {
            return Err(ended_during_lifetime_in(c, id, initial));
        }
        let owner = c
            .input_queue
            .owner(id, connection)
            .map_err(ControlError::invalid)?;
        let plan = crate::input_queue::Click {
            asked_ms: c.input_queue.now(),
            ..plan
        };
        let request = c
            .input_queue
            .submit(
                owner.clone(),
                operation,
                reason,
                Some(crate::input_queue::Plan::Click(plan)),
            )
            .map_err(ControlError::invalid)?;
        let (eff_purpose, eff_expect) =
            resolve_queue_intent(c, id, purpose.as_deref(), expect_secs);
        if eff_purpose.is_some() || eff_expect.is_some() {
            c.input_queue
                .set_intent(&owner, request, eff_purpose.as_deref(), eff_expect);
        }
        cx.notify();
        Ok((owner, request))
    })?;
    let params = json!({ "displayId": id, "action": "wait", "requestId": request, "timeout": 60 });
    let state = input_queue_action_as(
        core,
        connection,
        &Args(params.as_object().expect("queue params")),
        true,
        cx,
    )
    .await?;
    let r = &state["requests"][0];
    let ran = match r["state"].as_str() {
        Some("completed") => true,
        Some("stopped") if r["stopReason"] != "Replaced" && r["stopReason"] != "Withdrawn" => false,
        state_now => {
            let next = if state_now == Some("declined") {
                "The user declined: the same click again returns this answer. Use another way, such as act_on_element, or call request_help."
            } else {
                "The click runs with the user's pointer once they allow it and while your call waits: make the same click with real_input again to wait again, or use input_queue to inspect or withdraw it."
            };
            return Err(ControlError::input_pending(
                format!(
                    "The {} at ({x}, {y}) waits for the user to allow their pointer. No click was sent, not on the background route either. Input queue status: {state}. {}{next}",
                    verb.to_lowercase(),
                    mode_note(&state),
                ),
                state.get("queue").and_then(Value::as_array).cloned(),
            ));
        }
    };
    // The session is done with the user's pointer unless it has more
    // waiting: the approval ends and their pointer and app come back.
    let changed = r["failure"].as_str() == Some(real_click::CONTENT_CHANGED);
    let (waited, refusals, popup) = core.update(cx, |c, cx| {
        let asked = match c.input_queue.plan(request) {
            Some(crate::input_queue::Plan::Click(click)) => click.asked_ms,
            _ => c.input_queue.now(),
        };
        let waited = real_click::waited_seconds(asked, c.input_queue.now());
        let refusals = c
            .input_queue
            .content_changed(&owner, changed.then_some(token.as_str()));
        // Read before the request is forgotten.
        let popup = c.input_queue.popup_of(request);
        c.input_queue.loan_done(&owner, request);
        cx.notify();
        (waited, refusals, popup)
    });
    if ran {
        show_pointer(core, id, at, true, cx);
        let mut out = json!({
            "windowId": target.window_id,
            "route": "real_input",
            "requestId": request,
            "waitedSeconds": waited,
            "timing": r["timing"],
        });
        // The pop-up the click opened, in screenshot pixels, and whether
        // its app stays in front for the next action (ADR 0028).
        if let Some((popup, held)) = popup {
            let size = core
                .read_with(cx, |c, _| c.displays.get(id).map(|d| (d.width, d.height)))
                .unwrap_or(DEFAULT_SIZE);
            let scale = shot_scale(size);
            let area: Rect = cg::display_bounds(id);
            let frame = [
                ((popup.bounds.x - area.x) * scale).round() as i64,
                ((popup.bounds.y - area.y) * scale).round() as i64,
                (popup.bounds.width * scale).round() as i64,
                (popup.bounds.height * scale).round() as i64,
            ];
            out["popup"] = json!({
                "windowId": popup.window,
                "frame": { "x": frame[0], "y": frame[1], "width": frame[2], "height": frame[3] },
                "held": held,
            });
            let [x, y, w, h] = frame;
            let named = format!(
                "The click opened a pop-up: window {}, at ({x}, {y}), {w}×{h}.",
                popup.window
            );
            out["note"] = json!(if held {
                format!(
                    "{named} Agent Screen keeps its app in front, with the user's front app waiting behind it, until your next click, scroll, drag or element action on this display has run, the pop-up closes, the user touches the mouse or keyboard, or {} s pass. Choose in the pop-up now with a normal click. If the click focused a field, as a search box, type into it first with key and type: they keep the app in front and restart the {} s, so its results can show. Return, Escape and Tab end the hold unless a pop-up is still open after them. Use real_input again only for a click that opens a further pop-up.",
                    agent_screen_model::popup_hold::POPUP_HOLD_CAP_MS / 1000,
                    agent_screen_model::popup_hold::POPUP_HOLD_CAP_MS / 1000
                )
            } else {
                // A grant the user opened, or one their touch ended: the
                // front app is back, which closes such a pop-up.
                format!(
                    "{named} The approval ended with the click and the user's front app came back, and an app that shows its pop-ups only while in front closes them then: check the screenshot before you click in it. Agent Screen keeps such a pop-up open for your next action only in the Auto and YOLO Autonomy Modes."
                )
            });
        }
        return reply(out);
    }
    if changed && refusals >= 2 {
        return Err(ControlError::failed(format!(
            "Nothing was clicked: what is under ({x}, {y}) changed again while the request waited, {waited} s this time, so that area keeps changing, as a video or an animation does. Asking again would likely end the same way, and asks the user again. Use act_on_element on the element there instead, or call request_help."
        )));
    }
    // The pop-up closed while the click waited: nothing was pressed.
    if r["failure"].as_str() == Some(agent_screen_model::open_menu::AIM_GONE) {
        forget_shown(id);
        return Err(popup_closed(id, p));
    }
    if changed {
        return Err(ControlError::failed(format!(
            "Nothing was clicked: what is under ({x}, {y}) looks different from when you asked, {waited} s ago, so the click could land on something else, such as another row of a list that reordered. Take a new screenshot, find the target again, and ask again with real_input."
        )));
    }
    Err(ControlError::failed(format!(
        "The {} with the user's pointer stopped ({}{}); every button it pressed was let go. Take a screenshot before retrying. Input queue status: {state}",
        verb.to_lowercase(),
        r["stopReason"].as_str().unwrap_or("stopped"),
        r["failure"]
            .as_str()
            .map(|f| format!(": {f}"))
            .unwrap_or_default(),
    )))
}

/// The Input Queue's token for a real click on a menu item: the same press
/// made again finds its request.
fn menu_operation(target: WindowTarget, path: &[(usize, String)]) -> String {
    let path: Vec<String> = path
        .iter()
        .map(|(index, title)| format!("{index}={title}"))
        .collect();
    format!("menu:{}:{}", target.window_id, path.join("/"))
}

/// Choose an item of an Electron app's menu bar with a real click, once the
/// user allows it (ADR 0013, "Menu items of Electron apps"). Nothing goes
/// through accessibility while the request is outstanding: the item would
/// run twice, once as a shortcut.
async fn queued_menu_press(
    core: &Entity<Core>,
    connection: u64,
    id: DisplayId,
    p: &Args<'_>,
    target: WindowTarget,
    path: Vec<(usize, String)>,
    cx: &mut AsyncApp,
) -> Reply {
    let purpose = super::turn::purpose_arg(p.0)?;
    let expect_secs = super::turn::expect_seconds_arg(p.0)?;
    let area = cg::display_bounds(id);
    let app = off(cx, move || app::name(target.pid))
        .await
        .unwrap_or_else(|| "the app".into());
    let item = crate::input_queue::MenuItem {
        target,
        area,
        app: app.clone(),
        path,
    };
    let label = agent_screen_model::menu_press::label(&item.titles());
    let reason = format!("Choose {label} in {app} with a click on its menu");
    let operation = menu_operation(target, &item.path);
    let owner = core
        .read_with(cx, |c, _| c.input_queue.owner(id, connection))
        .map_err(ControlError::invalid)?;
    let request = core
        .update(cx, |c, cx| {
            let req = c.input_queue.submit(
                owner.clone(),
                operation,
                reason,
                Some(crate::input_queue::Plan::MenuItem(item)),
            )?;
            let (eff_purpose, eff_expect) =
                resolve_queue_intent(c, id, purpose.as_deref(), expect_secs);
            if eff_purpose.is_some() || eff_expect.is_some() {
                c.input_queue
                    .set_intent(&owner, req, eff_purpose.as_deref(), eff_expect);
            }
            cx.notify();
            Ok::<_, String>(req)
        })
        .map_err(ControlError::invalid)?;
    let params = json!({ "displayId": id, "action": "wait", "requestId": request, "timeout": 60 });
    let state = input_queue_action_as(
        core,
        connection,
        &Args(params.as_object().expect("queue params")),
        true,
        cx,
    )
    .await?;
    let r = &state["requests"][0];
    let ran = match r["state"].as_str() {
        Some("completed") => true,
        Some("stopped") if r["stopReason"] != "Replaced" && r["stopReason"] != "Withdrawn" => false,
        state_now => {
            let next = if state_now == Some("declined") {
                "The user declined: pressing the same item again returns this answer. Press it with real_input: false to send it as the shortcut, or call request_help."
            } else {
                "The click runs with the user's pointer once they allow it and while your call waits: press the same item again to wait again, or use input_queue to inspect or withdraw it. To send it as the shortcut instead, withdraw the request and press the item with real_input: false."
            };
            return Err(ControlError::input_pending(
                format!(
                    "{label} needs a real click, as Electron takes an item pressed through accessibility for its shortcut. No click was sent, and the item was not pressed through accessibility either. Input queue status: {state}. {}{next}",
                    mode_note(&state),
                ),
                state.get("queue").and_then(Value::as_array).cloned(),
            ));
        }
    };
    // The session is done with the user's pointer unless it has more
    // waiting: the approval ends and their pointer and app come back.
    core.update(cx, |c, cx| {
        c.input_queue.loan_done(&owner, request);
        cx.notify();
    });
    if ran {
        return reply(json!({
            "route": "real_input",
            "requestId": request,
            "note": format!("Chose {label} with a real click on the display's menu bar, as the user allowed. Electron saw a click, not a shortcut."),
        }));
    }
    Err(ControlError::failed(format!(
        "Choosing {label} with the user's pointer stopped ({}{}). No key was sent and any menu it opened was closed. Take a screenshot before retrying. Input queue status: {state}",
        r["stopReason"].as_str().unwrap_or("stopped"),
        r["failure"]
            .as_str()
            .map(|f| format!(": {f}"))
            .unwrap_or_default(),
    )))
}

// MARK: Parameters

pub(super) fn display(
    core: &Entity<Core>,
    p: &Args,
    live: bool,
    cx: &mut AsyncApp,
) -> Result<DisplayId, ControlError> {
    let id = p
        .int("displayId")
        .ok_or_else(|| ControlError::invalid("displayId is required"))? as DisplayId;
    let named = p.string("sessionKey").filter(|k| !k.is_empty());
    let own = |key: Option<&String>| named.is_some() && key == named.as_ref();
    core.read_with(cx, |c, _| match c.displays.get(id) {
        None => match c.displays.endings.get(id) {
            Some(e) => Err(ended_error(
                id,
                e.kind,
                e.reason,
                own(e.session_key.as_ref()),
            )),
            None => {
                if cg::physical_displays().contains(&id) {
                    Err(ControlError::not_found(format!(
                        "screen {id} is not attached; call use_display to attach to it"
                    )))
                } else {
                    Err(ControlError::not_found(format!(
                        "display {id} does not exist; call create_display again"
                    )))
                }
            }
        },
        Some(d) if live && let Some(reason) = d.ended => Err(ended_error(
            id,
            d.kind,
            reason,
            own(d.owner.as_ref().map(|o| &o.session_key)),
        )),
        Some(_) => Ok(id),
    })
}

/// A live display the user isn't operating.
fn acting_display(
    core: &Entity<Core>,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<DisplayId, ControlError> {
    let id = display(core, p, true, cx)?;
    if core.read_with(cx, |c, _| c.displays.get(id).is_some_and(|d| d.takeover)) {
        return Err(ControlError::takeover(format!(
            "the user is operating display {id}. Call wait_for_control to wait until they hand it back."
        )));
    }
    Ok(id)
}

/// A display the Agent Session may send input to right now.
async fn input_display(
    core: &Entity<Core>,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<DisplayId, ControlError> {
    let id = acting_display(core, p, cx)?;
    if is_user_display(core, id, cx) {
        return Ok(id);
    }
    let session = core.read_with(cx, |c, _| {
        c.displays
            .get(id)
            .and_then(|d| d.session().map(str::to_owned))
    });
    let generation = live_generation(core, id, cx);
    // Remember the windows before the action, so the settle after it can
    // tell which windows the action opened.
    let before = cx
        .background_executor()
        .spawn(async { cg::all_ids() })
        .await;
    // The display may have ended during that read, and its id may be
    // another session's by now, as a Spare reused under it: then nothing
    // is sent, and no action is kept for a display that has none.
    acting_display(core, p, cx)?;
    if !core.read_with(cx, |c, _| c.displays.in_use_by(id, session.as_deref())) {
        return Err(ControlError::not_found(format!(
            "display {id} belongs to another session; call create_display to get yours"
        )));
    }
    // The same session may have ended the display and taken its Spare back
    // under the same id: the baseline is of the display that ended.
    ensure_still_acting(
        core,
        id,
        generation,
        "while the action started; call create_display to get a display",
        cx,
    )?;
    // The action starts here, and so do the readings of what it opens:
    // the settle after it may wait out its whole 3 s (`LateScan`).
    let acted = Instant::now();
    let (readings, reader) = read_windows(acted, cx);
    BEFORE.with(|b| {
        b.borrow_mut().insert(
            id,
            Acted {
                before,
                scan: new_window::LateScan::new(acted),
                readings,
                _reader: reader,
            },
        )
    });
    Ok(id)
}

/// The generation of live display `id`, to check with `still_acting` after
/// an await.
fn live_generation(core: &Entity<Core>, id: DisplayId, cx: &mut AsyncApp) -> Option<u64> {
    core.read_with(cx, |c, _| c.displays.live_generation(id))
}

/// Ensure display `id` is still the live display `generation` named and
/// the user has not taken it over. Distinguishes active Takeover on the
/// same generation (`takeover`) from teardown or Spare reclaim (`not_found`).
fn ensure_still_acting(
    core: &Entity<Core>,
    id: DisplayId,
    generation: Option<u64>,
    context: &str,
    cx: &mut AsyncApp,
) -> Result<(), ControlError> {
    core.read_with(cx, |c, _| {
        let Some(g) = generation else {
            return Err(ControlError::not_found(format!(
                "display {id} ended {context}"
            )));
        };
        if !c.displays.is_same_live_display(id, g) {
            return Err(ControlError::not_found(format!(
                "display {id} ended {context}"
            )));
        }
        if c.displays.get(id).is_some_and(|d| d.takeover) {
            return Err(ControlError::takeover(format!(
                "the user took over display {id} {context}. Call wait_for_control to wait until they hand it back."
            )));
        }
        Ok(())
    })
}

/// The window on display `id` whose title bar is at a global point, held
/// there, for an agent's drag.
async fn title_bar_at(id: DisplayId, at: (f64, f64), cx: &mut AsyncApp) -> Option<Grab> {
    cx.background_executor()
        .spawn(async move { Grab::on_display(id, at) })
        .await
}

/// `title_bar_at` for a press that may be aimed at a pop-up (`aim`): the
/// press takes a window by its title bar only when that window is the
/// pop-up. Any other window there lies under the pop-up, or took its
/// place: the press goes on to the routes that press what is at the
/// point, which refuse it once the pop-up is gone (`aimed_at`).
async fn title_bar_for(
    id: DisplayId,
    at: (f64, f64),
    aim: Option<Aimed>,
    cx: &mut AsyncApp,
) -> Option<Grab> {
    title_bar_at(id, at, cx).await.filter(|grab| {
        let window = grab.target.window_id;
        aim.is_none_or(|aim| {
            agent_screen_model::open_menu::press_reaches(aim.window, Some((window, window)))
        })
    })
}

/// Move a held window as far as the pointer moved from the press.
async fn drag_to(grab: Grab, to: (f64, f64), cx: &mut AsyncApp) -> bool {
    cx.background_executor()
        .spawn(async move { grab.drag_to(to) })
        .await
}

/// A drag an agent holds on a display across calls, from left_mouse_down
/// to left_mouse_up, in a web page.
enum Hold {
    /// Through the app's DevTools pipe.
    Pipe(devtools::Drag),
}

thread_local! {
    static HOLDS: std::cell::RefCell<std::collections::HashMap<DisplayId, Hold>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

/// The user took the display over: any title-bar grab ends, and an agent's
/// drag held through a pipe lets go where it is, as a posted one does.
pub fn release_hold(id: DisplayId) {
    GRAB.with(|g| g.borrow_mut().remove(&id));
    if let Some(Hold::Pipe(drag)) = HOLDS.with(|h| h.borrow_mut().remove(&id)) {
        std::thread::spawn(move || drag.cancel());
    }
}

/// The user gave window `window` from display `id` to another session: a
/// drag the agent holds in it lets go, and a title-bar grab of it ends.
fn release_hold_on(id: DisplayId, window: u32) {
    let in_window = HOLDS.with(|h| {
        h.borrow()
            .get(&id)
            .is_some_and(|Hold::Pipe(drag)| drag.window() == window)
    });
    if in_window {
        release_hold(id);
    }
    GRAB.with(|g| {
        let mut grabs = g.borrow_mut();
        if grabs
            .get(&id)
            .is_some_and(|grab| grab.target.window_id == window)
        {
            grabs.remove(&id);
        }
    });
}

/// How a drag starting at a global point goes out (ADR 0010).
async fn web_route(at: (f64, f64), cx: &mut AsyncApp) -> Route {
    off(cx, move || {
        devtools::route(crate::mac::input::window_at(at), at)
    })
    .await
}

fn unmapped(why: String) -> ControlError {
    ControlError::failed(format!(
        "the app shows a web page there, but Agent Screen couldn't tell which of its pages is under the point ({why}), so nothing was sent. Take a screenshot and try again."
    ))
}

fn modifier_bits(m: crate::keychord::Modifiers) -> i64 {
    agent_screen_model::devtools::modifier_bits(m.alt, m.control, m.command, m.shift)
}

/// left_click_drag in a web page, through the app's DevTools pipe: a press,
/// a hold, 20 even steps and a pause before the release, as a posted drag
/// has. Nothing reaches WindowServer, so the session's button state and
/// the user's pointer stay theirs.
async fn pipe_drag(
    core: &Entity<Core>,
    id: DisplayId,
    page: devtools::Page,
    from: (f64, f64),
    to: (f64, f64),
    modifiers: crate::keychord::Modifiers,
    cx: &mut AsyncApp,
) -> Reply {
    if forwarder_stopped(core, id, cx) {
        return Err(ControlError::takeover(format!(
            "the user took over display {id}, so the drag was not sent. Call wait_for_control to wait until they hand it back."
        )));
    }
    // Keys go to the window dragged in, as after a posted drag.
    show_pointer(core, id, from, true, cx)
        .focus(page.window())
        .await;
    let bits = modifier_bits(modifiers);
    let mut drag = off(cx, move || devtools::Drag::press(page, from, bits))
        .await
        .map_err(|e| ControlError::failed(format!("the press didn't reach the page: {e}")))?;
    cx.background_executor()
        .timer(Duration::from_millis(100))
        .await;
    for at in agent_screen_model::devtools::path(from, to, 20) {
        if forwarder_stopped(core, id, cx) {
            let at = drag.at();
            off(cx, move || drag.cancel()).await;
            show_pointer(core, id, at, false, cx);
            return Err(ControlError::takeover(format!(
                "the user took over display {id} during the drag, which let go short of its target and dropped nothing. Call wait_for_control to wait until they hand it back."
            )));
        }
        let (back, moved) = off(cx, move || {
            let moved = drag.move_to(at);
            (drag, moved)
        })
        .await;
        drag = back;
        if let Err(e) = moved {
            off(cx, move || drag.cancel()).await;
            return Err(ControlError::failed(format!(
                "the drag stopped partway, as a move didn't reach the page: {e}"
            )));
        }
        show_pointer(core, id, at, false, cx);
        cx.background_executor()
            .timer(Duration::from_millis(16))
            .await;
    }
    cx.background_executor()
        .timer(Duration::from_millis(100))
        .await;
    off(cx, move || drag.release(to))
        .await
        .map_err(|e| ControlError::failed(format!("the release didn't reach the page: {e}")))?;
    show_pointer(core, id, to, false, cx);
    reply(json!({ "route": "devtools" }))
}

thread_local! {
    static GRAB: std::cell::RefCell<std::collections::HashMap<DisplayId, Grab>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
    /// Each display's latest agent action, while the display is in use
    /// (`forget_display`).
    static BEFORE: std::cell::RefCell<std::collections::HashMap<DisplayId, Acted>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

/// Display `id` ended, or closed: its latest action goes with it, which
/// stops that action's readings and looks, and so does a title bar the
/// agent held there. A display that closed empty stays connected as a
/// Spare, and the next session's display of its size has its id: it takes
/// over neither, so it adopts no window the earlier session's action
/// opened and drags none of its windows.
pub fn forget_display(id: DisplayId) {
    BEFORE.with(|b| b.borrow_mut().remove(&id));
    GRAB.with(|g| g.borrow_mut().remove(&id));
}

/// What an action's readings off the main thread have seen, shared with
/// the looks on it.
type Readings = std::sync::Arc<std::sync::Mutex<new_window::LateScan>>;

/// A display's latest agent action and what it may have opened.
struct Acted {
    /// Window ids before the action.
    before: std::collections::HashSet<u32>,
    /// What the looks on the main thread saw by the action's deadline,
    /// and the readings each look took in.
    scan: new_window::LateScan,
    /// What the readings off the main thread have seen by the deadline.
    readings: Readings,
    /// The readings themselves: they stop when a newer action takes this
    /// one's place.
    _reader: gpui::Task<()>,
}

/// Read the on-screen window ids from the action that started at `acted`
/// until its deadline, when `LateScan::next_reading` says. The first of
/// the pair holds what was seen by then, as it comes; dropping the second
/// stops the readings. All off the main thread, the clock included: a
/// reading is dated right after the ids are read, where they are read, so
/// a busy main thread neither delays a reading nor dates it late.
fn read_windows(acted: Instant, cx: &AsyncApp) -> (Readings, gpui::Task<()>) {
    let readings = Readings::new(std::sync::Mutex::new(new_window::LateScan::new(acted)));
    let seen = readings.clone();
    let executor = cx.background_executor().clone();
    let reader = cx.background_executor().spawn(async move {
        loop {
            let shown = cg::on_screen_ids();
            // Read after the ids, so a window that showed past the
            // deadline isn't taken as seen before it.
            let read = Instant::now();
            let next = {
                let mut scan = seen.lock().unwrap_or_else(|e| e.into_inner());
                scan.observe(read, shown);
                scan.next_reading(read)
            };
            let Some(next) = next else { return };
            executor
                .timer(next.saturating_duration_since(Instant::now()))
                .await;
        }
    });
    (readings, reader)
}

/// Whether the latest agent action on display `id` is still the one that
/// started at `acted`.
fn same_action(id: DisplayId, acted: Instant) -> bool {
    BEFORE.with(|b| {
        b.borrow()
            .get(&id)
            .is_some_and(|a| a.scan.current(Some(acted)))
    })
}

/// Windows the latest action opened in an app that has windows on the
/// display, such as TextEdit's new document after New Document, open where
/// the app chooses: the user's screen. Bring them to the display. Windows on
/// any Agent Display, the user's apps and older windows stay where they are.
async fn adopt_opened(core: &Entity<Core>, id: DisplayId, cx: &mut AsyncApp) {
    // When this look began: the presses are weighed against it and the
    // action's start, instants of one clock (#342).
    let look = Instant::now();
    let Some((before, acted)) = BEFORE.with(|b| {
        b.borrow()
            .get(&id)
            .filter(|a| a.scan.acted().elapsed() < Duration::from_secs(10))
            .map(|a| (a.before.clone(), a.scan.acted()))
    }) else {
        return;
    };
    // Most actions open nothing; the id list is cheap to compare.
    let shown = off(cx, cg::on_screen_ids).await;
    if shown.is_subset(&before) {
        return;
    }
    // Seen by this look: kept if it came by the action's deadline. A look
    // that comes after it takes what the readings saw in time.
    let read = Instant::now();
    let Some(scan) = BEFORE.with(|b| {
        let mut b = b.borrow_mut();
        let a = b.get_mut(&id).filter(|a| a.scan.acted() == acted)?;
        a.scan.observe(read, shown.iter().copied());
        a.scan
            .absorb(&a.readings.lock().unwrap_or_else(|e| e.into_inner()));
        Some(a.scan.clone())
    }) else {
        return;
    };
    if log::log_enabled!(log::Level::Debug) {
        let mut new: Vec<u32> = shown.difference(&before).copied().collect();
        new.sort_unstable();
        let in_time: Vec<u32> = new.iter().copied().filter(|w| scan.may_adopt(*w)).collect();
        log::debug!(
            "late window: display {id} looked {} ms after its action: new on screen {new:?}, seen within {} ms {in_time:?}",
            read.duration_since(acted).as_millis(),
            new_window::ACTION_WINDOW.as_millis()
        );
    }
    let agent_areas: Vec<Rect> = core.read_with(cx, |c, _| {
        c.displays
            .virtual_displays()
            .filter(|d| !d.is_ended())
            .map(|d| cg::display_bounds(d.id))
            .collect()
    });
    // The catches' rule: a window the user may have opened stays with
    // them, as does any window of an app they took back.
    let theirs = core.update(cx, |c, _| {
        sync_user_made(c, id);
        let Some(d) = c.displays.get(id) else {
            return (Default::default(), Default::default());
        };
        let undecided: std::collections::HashSet<u32> = c
            .kept_catches
            .iter()
            .filter(|(display, _)| *display == id)
            .flat_map(|(_, k)| k.undecided())
            .collect();
        (
            d.released.clone(),
            d.user_made
                .iter()
                .chain(&d.returned)
                .copied()
                .chain(undecided)
                .collect::<std::collections::HashSet<u32>>(),
        )
    });
    let (released, kept_out) = theirs;
    let opened = cx
        .background_executor()
        .spawn(async move {
            let pids: std::collections::HashSet<i32> = windows::on_display(id)
                .iter()
                .map(|w| w.target.pid)
                .collect();
            windows::all()
                .into_iter()
                .filter(|w| {
                    pids.contains(&w.target.pid)
                        && !released.contains(&w.target.pid)
                        && !kept_out.contains(&w.target.window_id)
                        && !before.contains(&w.target.window_id)
                        // First shown past the 3 s: may be the user's.
                        && scan.may_adopt(w.target.window_id)
                        && w.layer == 0
                        && !agent_areas.iter().any(|a| a.contains(w.bounds.mid()))
                })
                .map(|w| w.target)
                // The user's presses from the action on count, not only
                // those of the last 3 s: the last look comes after them.
                .partition::<Vec<_>, _>(|w| {
                    agent_screen_model::new_window::adopts(
                        acted,
                        look,
                        &crate::mac::catch::opener_presses(w.pid),
                    )
                })
        })
        .await;
    let (opened, left) = opened;
    // The user just acted on the app too: leave the window, and tell the
    // agent on its next screenshot.
    if !left.is_empty() {
        core.update(cx, |c, _| {
            c.left_alone.extend(left.iter().map(|w| (id, w.window_id)))
        });
    }
    // Decided for this action: its later looks pass them by. A newer
    // action that began during the lookup has its own windows from before
    // it, and its own looks decide what showed since.
    BEFORE.with(|b| {
        if let Some(a) = b.borrow_mut().get_mut(&id)
            && a.scan.current(Some(acted))
        {
            a.before
                .extend(left.iter().chain(&opened).map(|w| w.window_id));
        }
    });
    for target in opened {
        // A later action started while this one's windows moved: its own
        // looks decide the rest.
        if !same_action(id, acted) {
            return;
        }
        // The user may have pressed something during the lookup or the
        // windows moved before this one.
        let presses = off(cx, move || crate::mac::catch::opener_presses(target.pid)).await;
        // The agent may have acted again during the lookup.
        if !same_action(id, acted) {
            return;
        }
        if !agent_screen_model::new_window::adopts(acted, look, &presses) {
            core.update(cx, |c, _| c.left_alone.push((id, target.window_id)));
            continue;
        }
        // Only this window: if it closed, nothing of its app takes its
        // place, as an older document of the user's. The action is checked
        // again before the claim and each move.
        if let Err(e) = settle_exact(core, target, id, acted, cx).await {
            log::info!(
                "could not bring an opened window to display {id}: {}",
                e.message
            );
        }
    }
}

/// The error for a call on an ended display: why it ended and what to do
/// (#326). One the user closed means they want the agent to stop. `own`:
/// the asking session is the one the display belonged to.
fn ended_error(
    id: DisplayId,
    kind: crate::model::DisplayKind,
    reason: EndReason,
    own: bool,
) -> ControlError {
    ControlError::ended_for(
        agent_screen_model::ended::ended_message(id, kind, reason, own),
        own,
    )
}

/// The error for the asking session's own display that ended during its
/// call, using the captured `(kind, lifetime)` when available so handle reuse
/// cannot lose the original `EndReason`.
pub(super) fn ended_during_lifetime_in(
    c: &Core,
    id: DisplayId,
    initial: Option<(crate::model::DisplayKind, u64)>,
) -> ControlError {
    let found = match initial {
        Some((kind, lifetime)) => c
            .displays
            .ended_reason_for_lifetime(id, lifetime)
            .map(|r| (kind, r)),
        None => {
            let kind = c
                .displays
                .get(id)
                .map(|d| d.kind)
                .or_else(|| c.displays.endings.get(id).map(|e| e.kind))
                .unwrap_or(crate::model::DisplayKind::Virtual);
            c.displays.ended_reason(id).map(|r| (kind, r))
        }
    };
    match found {
        Some((kind, reason)) => ended_error(id, kind, reason, true),
        None => ControlError::ended_for(
            format!("display {id} has ended; call create_display for a new one"),
            true,
        ),
    }
}

pub(super) fn ended_during_lifetime(
    core: &Entity<Core>,
    id: DisplayId,
    initial: Option<(crate::model::DisplayKind, u64)>,
    cx: &AsyncApp,
) -> ControlError {
    core.read_with(cx, |c, _| ended_during_lifetime_in(c, id, initial))
}

/// The error for the asking session's own display that ended during its
/// call.
fn ended_during(core: &Entity<Core>, id: DisplayId, cx: &mut AsyncApp) -> ControlError {
    ended_during_lifetime(core, id, None, cx)
}

pub(super) async fn target(
    core: &Entity<Core>,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<(DisplayId, (f64, f64)), ControlError> {
    let id = input_display(core, p, cx).await?;
    Ok((id, global(core, id, p.require("x")?, p.require("y")?, cx)?))
}

/// Screenshot pixel → global point. Agents aim in the screenshot, which is
/// scaled down for displays over the image budget.
fn global(
    core: &Entity<Core>,
    id: DisplayId,
    x: f64,
    y: f64,
    cx: &mut AsyncApp,
) -> Result<(f64, f64), ControlError> {
    let size = display_size(core, id, cx);
    let scale = shot_scale(size);
    let (w, h) = ((size.0 * scale).round(), (size.1 * scale).round());
    // Half-open: x == w is the next display's first column.
    if !(0.0..w).contains(&x) || !(0.0..h).contains(&y) {
        return Err(ControlError::invalid(format!(
            "({}, {}) is outside the {}×{} screenshot",
            x as i64, y as i64, w as i64, h as i64
        )));
    }
    let bounds: Rect = cg::display_bounds(id);
    Ok((bounds.x + x / scale, bounds.y + y / scale))
}

/// The strip at the top of the display holds the user's menu bar, left out
/// of screenshots: a click there would reach the user's front app. Main
/// thread.
fn outside_menu_bar(id: DisplayId, (_, y): (f64, f64)) -> Result<(), ControlError> {
    if y - cg::display_bounds(id).y < crate::mac::menubar_height(id) {
        return Err(ControlError::invalid(
            "that is the reserved menu bar strip at the top, which belongs to the user's app. \
             For app menus, press a menubaritem from get_window_state. If a zoomed window's toolbar is here, \
             use place_window with its window_id and x, y, width, height to move or shrink it below the strip; \
             read the returned window frame. If those arguments are missing, collect get_diagnostics in this MCP session before restarting its client.",
        ));
    }
    Ok(())
}

/// Show the Agent Pointer at a global point; returns the display's input queue.
fn show_pointer(
    core: &Entity<Core>,
    id: DisplayId,
    at: (f64, f64),
    click: bool,
    cx: &mut AsyncApp,
) -> crate::mac::input::Forwarder {
    let bounds = cg::display_bounds(id);
    let active_agent = core.read_with(cx, |c, _| {
        c.displays
            .get(id)
            .is_some_and(|d| !d.takeover && !d.is_ended())
    });
    crate::mac::recording::pointer(
        id,
        (at.0 - bounds.x, at.1 - bounds.y),
        (bounds.width, bounds.height),
        click,
        active_agent,
    );
    core.update(cx, |c, cx| {
        c.displays
            .point(id, at.0 - bounds.x, at.1 - bounds.y, click);
        cx.notify();
        c.forwarder(id)
    })
}

async fn window_on(
    core: &Entity<Core>,
    id: DisplayId,
    p: &Args<'_>,
    cx: &AsyncApp,
) -> Result<windows::Window, ControlError> {
    let window = p
        .int("windowId")
        .ok_or_else(|| ControlError::invalid("windowId is required"))?;
    let user = is_user_display(core, id, cx);
    let (found, presence) = off(cx, move || {
        let list = if user {
            windows::on_user_display(id)
        } else {
            windows::on_display(id)
        };
        let found = list
            .into_iter()
            .find(|w| w.target.window_id as i64 == window);
        // A window the display listed that shows nowhere now may still be
        // open: say why, and what to ask the user. Asked only when it isn't
        // on the display; any other window id stays a plain not_found.
        let presence = match (&found, u32::try_from(window)) {
            (None, Ok(w)) if !user => {
                windows::seen_on(id, w).map(|seen| windows::presence(id, seen.target))
            }
            _ => None,
        };
        (found, presence)
    })
    .await;
    if let Some(found) = found {
        return Ok(found);
    }
    match presence.and_then(|p| p.advice(window, id)) {
        Some(advice) => Err(ControlError::off_screen(advice)),
        None => Err(ControlError::not_found(format!(
            "no window {window} on display {id}; see list_windows"
        ))),
    }
}

fn modifiers(p: &Args) -> Result<crate::keychord::Modifiers, ControlError> {
    let names: Vec<String> = match p.0.get("modifiers") {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|v| v.as_str().map(String::from))
            .collect(),
        _ => Vec::new(),
    };
    KeyChord::parse_modifiers(&names).map_err(|e| ControlError::invalid(e.to_string()))
}

/// Optional traversal scope is strict even on the raw control socket.
fn read_scope(p: &Args<'_>) -> Result<agent_screen_model::tree::Scope, ControlError> {
    let number = |key: &str| match p.0.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .map(Some)
            .ok_or_else(|| ControlError::invalid(format!("{key} must be a non-negative integer"))),
    };
    Ok(agent_screen_model::tree::Scope {
        root: number("root")?,
        max_depth: number("maxDepth")?,
    })
}

/// A number retained from this window, checked against its live AX parent
/// chain. Failure is an invalid root, never a claim that the window closed.
async fn read_root(
    core: &Entity<Core>,
    id: DisplayId,
    target: WindowTarget,
    root: Option<usize>,
    cx: &mut AsyncApp,
) -> Result<Option<ax::Sendable>, ControlError> {
    let Some(number) = root else { return Ok(None) };
    let element = core.read_with(cx, |c, _| {
        c.elements.get(&(id, target.window_id)).and_then(|numbers| numbers.get(number)).cloned()
    }).ok_or_else(|| ControlError::invalid(format!(
        "root element {number} is unavailable in this window; call get_window_state without root and with a small max_depth to find it"
    )))?;
    let retained = ax::Sendable(element.clone());
    match off(cx, move || ax::belongs(retained.get(), target, false)).await {
        Some(true) => {}
        Some(false) => {
            return Err(ControlError::invalid(format!(
                "root element {number} no longer belongs to this window; call get_window_state without root to find it again"
            )));
        }
        None => {
            return Err(ControlError::failed(
                "the app didn't answer accessibility in time; it may be busy. Nothing was done; try again shortly",
            ));
        }
    }
    Ok(Some(ax::Sendable(element)))
}

thread_local! {
    /// Waits for change by connection and the MCP's wait id: running ones,
    /// with the way to stop each when its MCP call is cancelled, and cancels
    /// that came before their wait registered.
    static WAITS: std::cell::RefCell<std::collections::HashMap<(u64, u64), WaitSlot>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

enum WaitSlot {
    Running(futures::channel::oneshot::Sender<()>),
    /// Cancelled before it started, at this time.
    Cancelled(Instant),
}

/// Forget early cancels older than this, as for a wait that never came.
const EARLY_CANCEL: Duration = Duration::from_secs(30);

/// Register a wait: the receiver its cancel fires, or None when the cancel
/// already came.
fn register_wait(key: (u64, u64)) -> Option<futures::channel::oneshot::Receiver<()>> {
    WAITS.with(|w| {
        let mut waits = w.borrow_mut();
        waits.retain(
            |_, slot| !matches!(slot, WaitSlot::Cancelled(at) if at.elapsed() > EARLY_CANCEL),
        );
        if matches!(waits.remove(&key), Some(WaitSlot::Cancelled(_))) {
            return None;
        }
        let (tx, rx) = futures::channel::oneshot::channel();
        waits.insert(key, WaitSlot::Running(tx));
        Some(rx)
    })
}

/// Stop a running wait, or remember the cancel for one not started yet.
fn cancel_wait(key: (u64, u64)) {
    WAITS.with(|w| {
        let mut waits = w.borrow_mut();
        match waits.remove(&key) {
            Some(WaitSlot::Running(stop)) => {
                let _ = stop.send(());
            }
            _ => {
                waits.insert(key, WaitSlot::Cancelled(Instant::now()));
            }
        }
    });
}

/// Takes a running wait out of `WAITS` however it ends.
struct Waiting(Option<(u64, u64)>);

impl Drop for Waiting {
    fn drop(&mut self) {
        if let Some(key) = self.0 {
            WAITS.with(|w| {
                let mut waits = w.borrow_mut();
                if matches!(waits.get(&key), Some(WaitSlot::Running(_))) {
                    waits.remove(&key);
                }
            });
        }
    }
}

/// wait_for_change: read one window's tree, off the main thread, until a
/// condition holds against the baseline, the window goes, the display
/// ends, the connection closes, the MCP cancels the call or the time is
/// up. The baseline is the tree the agent last got in this scope, which
/// the MCP sends, or the first read. Reads work in a Takeover, as
/// windowState's do.
async fn wait_for_change(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    use agent_screen_model::watch;
    let cancelled = || ControlError::failed("the wait was cancelled");
    // Registered before anything waits, so a cancel can't slip in first.
    // Without a wait id, from an older MCP, nothing cancels it.
    let key = p.int("waitId").map(|wait| (connection, wait as u64));
    let (_never, idle) = futures::channel::oneshot::channel();
    let mut cancel = match key {
        Some(key) => register_wait(key).ok_or_else(cancelled)?,
        None => idle,
    }
    .fuse();
    let _waiting = Waiting(key);
    let scope = read_scope(p)?;
    let conditions = watch::Conditions::from_json(p.0.get("conditions").unwrap_or(&Value::Null))
        .map_err(ControlError::invalid)?;
    let timeout = watch::timeout(p.number("timeoutSeconds")).map_err(ControlError::invalid)?;
    let id = display(core, p, true, cx)?;
    // A window away on a visit: wait until it is back (ADR 0030).
    if let Some(w) = p.int("windowId").map(|w| w as u32)
        && away_from(core, id, w, cx)
    {
        return wait_back(core, id, w, timeout, &mut cancel, cx).await;
    }
    let binding = display_binding(core, id, cx);
    let window = window_on(core, id, p, cx).await?;
    let target = window.target;
    if binding.kind == crate::model::DisplayKind::User {
        verify_user_display_window_read(core, &binding, target, cx).await?;
    }
    let root = read_root(core, id, target, scope.root, cx).await?;
    let area = cg::display_bounds(id);
    let origin = (area.x, area.y);
    let scale = display_scale(core, id, cx);
    let started = Instant::now();
    let deadline = started + timeout;
    // The agent's tree names numbers of this app run only if it read the
    // window since the app started.
    let numbered = core.read_with(cx, |c, _| c.elements.contains_key(&(id, target.window_id)));
    let baseline = p
        .string("baseline")
        .filter(|_| numbered)
        .map(|tree| watch::Read {
            tree,
            truncated: p.flag("baselineTruncated"),
        });
    let from_agent = baseline.is_some();
    let mut watch = watch::Watch::new(conditions, baseline);
    let mut depth_limited = false;
    let mut count = None;
    let mut unanswered = 0;
    let waited = |started: Instant| (started.elapsed().as_secs_f64() * 10.0).round() / 10.0;
    let outcome = loop {
        let (closed, ended, reason) = core.read_with(cx, |c, _| {
            let d = c.displays.get(id);
            (
                c.closed.contains(&connection),
                d.is_none_or(|d| d.is_ended() || d.lifetime != binding.lifetime),
                c.displays.ended_reason(id),
            )
        });
        if closed {
            return Err(ControlError::failed("the connection closed"));
        }
        if ended {
            return Ok(json!({
                "outcome": "displayEnded",
                "closedByUser": reason == Some(EndReason::ClosedByUser),
                "endedReason": reason.map(EndReason::tag),
                "endedMessage": reason
                    .map(|r| agent_screen_model::ended::ended_message(id, binding.kind, r, true)),
                "waitedSeconds": waited(started),
            }));
        }
        if binding.kind == crate::model::DisplayKind::User {
            authorize_user_display_pid_read(core, &binding, target.pid, cx).await?;
        }
        let window_id = target.window_id;
        // Off the display and on screen elsewhere, it left. Off screen, it
        // closed, or it is still open: minimized, its app hidden, or on a
        // Space the display isn't showing. Why is asked only then.
        let (here, elsewhere) = if binding.kind == crate::model::DisplayKind::User {
            off(cx, move || {
                let on_user = windows::on_user_display(id)
                    .iter()
                    .any(|w| w.target.window_id == window_id);
                if on_user {
                    (true, false)
                } else {
                    windows::window_presence(id, window_id)
                }
            })
            .await
        } else {
            off(cx, move || windows::window_presence(id, window_id)).await
        };
        // It went on a visit to another session: say so now; a wait on it
        // again waits until it is back.
        if !here && away_from(core, id, window_id, cx) {
            return Ok(json!({
                "outcome": "went",
                "waitedSeconds": waited(started),
            }));
        }
        if !here {
            let presence = if elsewhere {
                Presence::Elsewhere
            } else {
                off(cx, move || windows::presence(id, target)).await
            };
            // Back on the display meanwhile: go on waiting.
            if let Some(outcome) = presence.outcome() {
                if binding.kind == crate::model::DisplayKind::User {
                    authorize_user_display_pid_read(core, &binding, target.pid, cx).await?;
                }
                return Ok(json!({
                    "outcome": outcome,
                    "waitedSeconds": waited(started),
                }));
            }
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        let read_root = root.as_ref().map(|r| ax::Sendable(r.get().clone()));
        let read_started = Instant::now();
        let read = cx.background_executor().spawn(async move {
            ax::snapshot(
                target,
                origin,
                scale,
                read_root.map(|r| r.0),
                scope.max_depth,
            )
        });
        // A read still running at the deadline is left to finish alone.
        let timer = cx.background_executor().timer(remaining.max(watch::POLL));
        let snapshot = futures::select! {
            snapshot = FutureExt::fuse(read) => snapshot,
            _ = FutureExt::fuse(timer) => break "timedOut",
            _ = cancel => return Err(cancelled()),
        };
        let read_time = read_started.elapsed();
        match snapshot {
            Ok(snapshot) => {
                if binding.kind == crate::model::DisplayKind::User {
                    verify_user_display_window_read(core, &binding, target, cx).await?;
                }
                count = Some(snapshot.elements.len());
                depth_limited |= snapshot.depth_limited;
                let truncated = snapshot.truncated;
                let complete = scope.root.is_none() && !truncated && !snapshot.depth_limited;
                let tree = core.update(cx, |c, _| {
                    let numbers = c.elements.entry((id, target.window_id)).or_default();
                    numbers::relabel(
                        &snapshot.tree,
                        &numbers.refresh(snapshot.elements, complete),
                    )
                });
                let fired = watch.read(watch::Read { tree, truncated });
                if !fired.is_empty() {
                    let names: Vec<&str> = fired.iter().map(|f| f.name()).collect();
                    let matched: Vec<&String> = fired.iter().flat_map(|f| f.elements()).collect();
                    return Ok(json!({
                        "outcome": "fired",
                        "fired": names,
                        "matched": matched,
                        "changes": watch.changes(),
                        "tree": watch.last().map(|r| &r.tree),
                        "treeTruncated": truncated,
                        "elements": count,
                        "truncated": watch.any_cut(),
                        "depthLimited": depth_limited,
                        "baselineFromAgent": from_agent,
                        "takeover": takeover(core, id, cx),
                        "waitedSeconds": waited(started),
                    }));
                }
            }
            Err(ax::SnapshotError::RootUnavailable) => {
                if binding.kind == crate::model::DisplayKind::User {
                    authorize_user_display_pid_read(core, &binding, target.pid, cx).await?;
                }
                return Ok(json!({ "outcome": "rootGone", "waitedSeconds": waited(started) }));
            }
            // Busy or not answering: try again at the next read.
            Err(ax::SnapshotError::WindowUnavailable) => unanswered += 1,
        }
        if Instant::now() >= deadline {
            break "timedOut";
        }
        let gap = watch::poll_gap(read_time, watch.quiet())
            .min(deadline.saturating_duration_since(Instant::now()));
        let timer = cx.background_executor().timer(gap);
        futures::select! {
            _ = FutureExt::fuse(timer) => {}
            _ = cancel => return Err(cancelled()),
        }
    };
    if binding.kind == crate::model::DisplayKind::User {
        authorize_user_display_pid_read(core, &binding, target.pid, cx).await?;
    }
    Ok(json!({
        "outcome": outcome,
        "changes": watch.changes(),
        "tree": watch.last().map(|r| &r.tree),
        "treeTruncated": watch.last().is_some_and(|r| r.truncated),
        "elements": watch.last().and(count),
        "unanswered": unanswered,
        "truncated": watch.any_cut(),
        "depthLimited": depth_limited,
        "disappearsAbsent": watch.disappears_absent(),
        "baselineFromAgent": from_agent,
        "takeover": takeover(core, id, cx),
        "waitedSeconds": waited(started),
    }))
}

/// Window `window` is away from display `id` on a visit (ADR 0030).
fn away_from(core: &Entity<Core>, id: DisplayId, window: u32, cx: &AsyncApp) -> bool {
    core.read_with(cx, |c, _| {
        c.displays
            .turns
            .slot(window)
            .is_some_and(|s| s.holder != id && s.away.as_ref().is_some_and(|a| a.from == id))
    })
}

/// wait_for_change on a window away on a visit: it returns when the window
/// is back (`back`), when it will not come back (`gone`), or at the
/// timeout.
async fn wait_back(
    core: &Entity<Core>,
    id: DisplayId,
    window: u32,
    timeout: Duration,
    mut cancel: &mut futures::future::Fuse<futures::channel::oneshot::Receiver<()>>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let started = Instant::now();
    let waited = || (started.elapsed().as_secs_f64() * 10.0).round() / 10.0;
    loop {
        let (back, away, live) = core.read_with(cx, |c, _| {
            let slot = c.displays.turns.slot(window);
            (
                slot.is_some_and(|s| s.holder == id && !s.moving),
                slot.is_some_and(|s| s.away.as_ref().is_some_and(|a| a.from == id)),
                c.displays.get(id).is_some_and(|d| d.is_live()),
            )
        });
        if back {
            return Ok(json!({ "outcome": "back", "waitedSeconds": waited() }));
        }
        if !live {
            return Ok(json!({ "outcome": "displayEnded", "waitedSeconds": waited() }));
        }
        if !away {
            return Ok(json!({ "outcome": "gone", "waitedSeconds": waited() }));
        }
        if started.elapsed() >= timeout {
            return Ok(json!({ "outcome": "timedOut", "waitedSeconds": waited() }));
        }
        let timer = cx.background_executor().timer(Duration::from_millis(250));
        futures::select! {
            _ = FutureExt::fuse(timer) => {}
            _ = cancel => return Err(ControlError::failed("the wait was cancelled")),
        }
    }
}

/// Whether the user is operating display `id`.
/// The user took over display `id` while the agent's input waited to go
/// out, so the rest of it never went (#287, ADR 0004). `some` when part of
/// it went out before.
fn stopped_input(id: DisplayId, what: &str, some: bool) -> ControlError {
    let sent = if some {
        "after part of it went out"
    } else {
        "before it went out"
    };
    ControlError::takeover(format!(
        "the user took over display {id} {sent}, so the rest of {what} was not sent. Call wait_for_control to wait until they hand it back."
    ))
}

fn takeover(core: &Entity<Core>, id: DisplayId, cx: &mut AsyncApp) -> bool {
    core.read_with(cx, |c, _| c.displays.get(id).is_some_and(|d| d.takeover))
}

/// Loosely typed request parameters from JSON.
pub(super) struct Args<'a>(pub(super) &'a Params);

impl Args<'_> {
    pub(super) fn string(&self, key: &str) -> Option<String> {
        self.0.get(key)?.as_str().map(String::from)
    }
    pub(super) fn number(&self, key: &str) -> Option<f64> {
        self.0.get(key)?.as_f64()
    }
    pub(super) fn int(&self, key: &str) -> Option<i64> {
        let value = self.0.get(key)?;
        value.as_i64().or_else(|| value.as_f64().map(|f| f as i64))
    }
    pub(super) fn bool(&self, key: &str) -> Option<bool> {
        self.0.get(key)?.as_bool()
    }
    pub(super) fn flag(&self, key: &str) -> bool {
        self.bool(key) == Some(true)
    }
    pub(super) fn require(&self, key: &str) -> Result<f64, ControlError> {
        self.number(key)
            .ok_or_else(|| ControlError::invalid(format!("{key} is required")))
    }
}

#[cfg(test)]
mod launch_tests {
    use super::*;

    fn ago(ms: u64) -> Instant {
        Instant::now() - Duration::from_millis(ms)
    }

    #[test]
    fn subtree_socket_scope_rejects_invalid_numbers() {
        for value in [json!(-1), json!(1.5), json!("2"), json!(true)] {
            for key in ["root", "maxDepth"] {
                let mut p = Params::new();
                p.insert(key.into(), value.clone());
                assert!(read_scope(&Args(&p)).is_err());
            }
        }
        let p = json!({"root": 0, "maxDepth": 2})
            .as_object()
            .unwrap()
            .clone();
        assert_eq!(
            read_scope(&Args(&p)).unwrap(),
            agent_screen_model::tree::Scope {
                root: Some(0),
                max_depth: Some(2)
            }
        );
    }

    #[test]
    fn routes_file_urls() {
        let dir = std::env::temp_dir().join(format!("agent-screen-route-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a b.html");
        std::fs::write(&file, "x").unwrap();
        let url = format!("file://{}", file.to_string_lossy().replace(' ', "%20"));
        let path = Some(file.to_string_lossy().into_owned());
        // Not a browser: the path, with or without a fragment or query.
        assert_eq!(file_target(Some(&url), false).unwrap(), path);
        assert_eq!(file_target(Some(&format!("{url}#x")), false).unwrap(), path);
        assert_eq!(
            file_target(Some(&format!("{url}?q=1")), false).unwrap(),
            path
        );
        // A browser keeps the URL, and gets one for a path (#168).
        assert_eq!(file_target(Some(&format!("{url}#x")), true).unwrap(), None);
        assert_eq!(
            file_target(path.as_deref(), true).unwrap(),
            Some(agent_screen_model::launch::file_url(
                path.as_deref().unwrap()
            ))
        );
        // An app that isn't a browser opens the path as it is.
        assert_eq!(file_target(path.as_deref(), false).unwrap(), None);
        // Missing files fail for both; other targets pass through.
        assert!(file_target(Some("file:///no/such/file.html"), true).is_err());
        assert_eq!(
            file_target(Some("https://example.com"), false).unwrap(),
            None
        );
        assert_eq!(file_target(None, false).unwrap(), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn reads_file_urls() {
        assert_eq!(
            ax::file_url_path("file:///Users/me/My%20Notes/a%C3%A9.txt"),
            Some(std::path::PathBuf::from("/Users/me/My Notes/aé.txt"))
        );
        assert_eq!(
            ax::file_url_path("file://localhost/tmp/x/"),
            Some(std::path::PathBuf::from("/tmp/x"))
        );
        assert_eq!(ax::file_url_path("https://example.com"), None);
        // A page's query and fragment aren't part of its file.
        assert_eq!(
            ax::file_url_path("file:///tmp/a.html#sec"),
            Some(std::path::PathBuf::from("/tmp/a.html"))
        );
        assert_eq!(
            ax::file_url_path("file:///tmp/a%2Fb.html?q=1"),
            Some(std::path::PathBuf::from("/tmp/a/b.html"))
        );
    }

    #[test]
    fn a_running_app_gets_a_short_turn() {
        // Command-N: 3 s from the key press.
        assert!(!waited_long_enough(true, ago(1000), ago(1500), None));
        assert!(waited_long_enough(true, ago(3500), ago(4000), None));
        // A file: 2 s from when `open` returned...
        assert!(!waited_long_enough(
            false,
            ago(0),
            ago(1000),
            Some(ago(500))
        ));
        assert!(waited_long_enough(
            false,
            ago(0),
            ago(3000),
            Some(ago(2500))
        ));
        // ...and 4 s from the request at most, even while `open` runs.
        assert!(!waited_long_enough(false, ago(0), ago(3000), None));
        assert!(waited_long_enough(false, ago(0), ago(4500), None));
    }
}

#[cfg(test)]
mod frame_request_tests {
    use super::*;

    #[test]
    fn actual_frame_writer_receives_usable_geometry_and_no_default_write() {
        let area = Rect::new(4448.0, -1931.0, 1440.0, 900.0);
        let scale = shot_scale((1440.0, 900.0));
        let full = FrameRequest {
            x: Some(0.0),
            y: Some(0.0),
            width: Some(1356.0),
            height: Some(848.0),
        };
        let mut written = None;
        assert!(
            apply_frame_request(full, area, area, scale, 33.0, |frame| {
                written = Some(frame);
                Ok(())
            })
            .unwrap()
        );
        let frame = written.unwrap();
        assert_eq!(frame.y, -1898.0);
        assert_eq!(frame.height, 867.0);
        assert_eq!(frame.max_y(), area.max_y());
        let mut again = None;
        apply_frame_request(full, frame, area, scale, 33.0, |frame| {
            again = Some(frame);
            Ok(())
        })
        .unwrap();
        assert_eq!(
            again, written,
            "repeating the same explicit placement is idempotent"
        );
        assert!(
            !apply_frame_request(
                FrameRequest::default(),
                area,
                area,
                scale,
                33.0,
                |_| panic!("a default placement must not resize a window")
            )
            .unwrap()
        );
        let ordinary = Rect::new(4500.0, -1800.0, 800.0, 600.0);
        let partial = FrameRequest {
            x: Some(80.0),
            ..Default::default()
        };
        assert!(
            !apply_frame_request(partial, ordinary, area, scale, 33.0, |frame| {
                assert_eq!(frame.x, area.x + 80.0 / scale);
                assert_eq!(frame.y, ordinary.y);
                assert_eq!(frame.width, ordinary.width);
                assert_eq!(frame.height, ordinary.height);
                Ok(())
            })
            .unwrap()
        );
        assert!(
            !apply_frame_request(full, area, area, scale, 0.0, |frame| {
                assert_eq!(frame, full.resolve(area, area, scale));
                Ok(())
            })
            .unwrap()
        );
    }
}

#[cfg(test)]
mod key_window_refusal_tests {
    use crate::mac::input::Refused;

    #[test]
    fn a_refusal_names_the_focused_window_and_what_to_do_instead() {
        let refused = Refused {
            app: "TextEdit".into(),
            window: Some("Notes".into()),
        };
        let message = super::refused_error(&refused, 7).message;
        assert!(
            message.contains(r#"TextEdit's focused window, "Notes", is not on an Agent Display"#)
        );
        assert!(message.contains("refused the keys before sending any"));
        assert!(message.contains("insert_text or set_value"));
        assert!(message.contains("display 7"));
    }

    #[test]
    fn a_refusal_says_when_accessibility_named_no_window() {
        let refused = Refused {
            app: "TextEdit".into(),
            window: None,
        };
        let message = super::refused_error(&refused, 7).message;
        assert!(message.contains("Accessibility could not say which window of TextEdit has focus"));
    }
}

#[cfg(test)]
mod handle_one_arm_tests {
    use super::{Arm, ControlError, finish_arm, reply};
    use serde_json::json;

    #[test]
    fn finish_arm_refreshes_only_for_tail_outcomes() {
        let mut refreshed = 0;
        let ok = finish_arm(Ok(Arm::Finish(Ok(json!({ "windowId": 1 })))), || {
            refreshed += 1;
        })
        .unwrap();
        assert_eq!(refreshed, 1);
        assert_eq!(ok.get("windowId"), Some(&json!(1)));

        let err = finish_arm(
            Ok(Arm::Finish(Err(ControlError::not_found("none")))),
            || {
                refreshed += 1;
            },
        );
        assert_eq!(refreshed, 2);
        assert!(err.is_err());

        let early_ok = finish_arm(Ok(Arm::Early(reply(json!({ "route": "queued" })))), || {
            refreshed += 1;
        })
        .unwrap();
        assert_eq!(refreshed, 2);
        assert_eq!(early_ok.get("route"), Some(&json!("queued")));

        let early_err = finish_arm(Ok(Arm::Early(Err(ControlError::takeover("user")))), || {
            refreshed += 1;
        });
        assert_eq!(refreshed, 2);
        assert!(early_err.is_err());

        let propagated_err = finish_arm(Err(ControlError::invalid("bad")), || {
            refreshed += 1;
        });
        assert_eq!(refreshed, 2);
        assert!(propagated_err.is_err());
    }

    #[test]
    fn change_count_hold_keeps_safety_timer_waiting_across_threads_until_released() {
        use super::{SafetyTimerStep, count_holds, hold_change_counting, safety_timer_step};
        use std::sync::mpsc;

        let id = 4242;
        assert_eq!(count_holds(id), 0);
        assert_eq!(
            safety_timer_step(true, count_holds(id)),
            SafetyTimerStep::StopCounting
        );

        // Take a hold on a background thread and verify visibility on the test
        // thread, then move the hold across threads and drop it on the test
        // thread so cross-thread create/drop never drifts.
        let (ready_tx, ready_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let bg_hold = hold_change_counting(id);
            ready_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            bg_hold
        });
        ready_rx.recv().unwrap();

        assert_eq!(count_holds(id), 1);
        assert_eq!(
            safety_timer_step(true, count_holds(id)),
            SafetyTimerStep::KeepWaiting
        );
        assert_eq!(
            safety_timer_step(false, count_holds(id)),
            SafetyTimerStep::Superseded
        );

        // Overlapping hold on this thread keeps count at 2 until both drop.
        let settle_hold = hold_change_counting(id);
        assert_eq!(count_holds(id), 2);
        drop(settle_hold);
        assert_eq!(count_holds(id), 1);
        assert_eq!(
            safety_timer_step(true, count_holds(id)),
            SafetyTimerStep::KeepWaiting
        );

        release_tx.send(()).unwrap();
        let moved_hold = worker.join().unwrap();
        assert_eq!(count_holds(id), 1);
        drop(moved_hold);
        assert_eq!(count_holds(id), 0);
        assert_eq!(
            safety_timer_step(true, count_holds(id)),
            SafetyTimerStep::StopCounting
        );
    }
}

#[cfg(test)]
mod permission_tests {
    #[test]
    fn reset_permissions_works_without_the_permissions_it_resets() {
        assert!(!super::needs_permissions("resetPermissions"));
        assert!(super::needs_permissions("createDisplay"));
    }
}

#[cfg(test)]
mod reopen_state_tests {
    use super::*;
    use crate::mac::catch::Towards;

    #[test]
    fn activation_and_input_latch_persist_and_invalidate_on_forget_or_pid_reuse() {
        let mut s = ReopenState::default();
        let now = Instant::now();
        let target = WindowTarget {
            pid: 42,
            window_id: 900,
        };

        // Transient activation while watching blocks promotion permanently.
        let w1 = s.begin_watch(42, now);
        s.note_pid_activated(42);
        s.note_pid_activated(99);
        assert_eq!(s.promote_watch(w1, target, None), None);

        // Clean watch promotes to a token; subsequent activation latches forever.
        let w2 = s.begin_watch(42, now);
        let tok = s.promote_watch(w2, target, None).expect("promoted");
        assert_eq!(s.token_for(target), Some(tok));
        assert!(!s.windows[&900].user_took);
        s.note_pid_activated(42);
        s.note_pid_activated(100);
        assert!(s.windows[&900].user_took);

        // Explicit forget (e.g. GUI/MCP Hand Over or Take Back) invalidates token.
        s.forget(900);
        assert_eq!(s.token_for(target), None);

        // User input on window or resolved background click latches permanently,
        // and clicks stamped before a newer watch started do not latch it.
        let w3 = s.begin_watch(42, now);
        let tok3 = s.promote_watch(w3, target, None).expect("promoted");
        let after = now + Duration::from_millis(5);
        s.note_user_input(Towards::Window(901, Some(77)), after);
        assert_eq!(s.pending_clicks, vec![(after, 901)]);
        let newer = now + Duration::from_millis(10);
        let w_newer = s.begin_watch(42, newer);
        s.apply_resolved_clicks(&[(after, 42)]);
        assert!(s.windows[&900].user_took);
        assert!(
            !s.watches[&w_newer].user_took,
            "click before watch start must not latch newer watch"
        );
        s.watches.remove(&w_newer);

        // Stale lookup for a different PID does NOT delete a recycled window's
        // valid token; it simply returns None.
        let reused = WindowTarget {
            pid: 88,
            window_id: 900,
        };
        assert_eq!(s.token_for(reused), None);
        assert_eq!(
            s.token_for(target),
            Some(tok3),
            "read-only PID mismatch must preserve existing window token"
        );

        // Dead window IDs older than `prune_before_token` are pruned on next
        // promotion, while concurrently promoted newer tokens survive an older
        // CG snapshot (#413).
        let snap_watermark = s.next_token;
        let w_concurrent = s.begin_watch(66, now);
        let concurrent = WindowTarget {
            pid: 66,
            window_id: 906,
        };
        let tok_concurrent = s
            .promote_watch(w_concurrent, concurrent, None)
            .expect("promoted concurrent");
        let w5 = s.begin_watch(55, now);
        let other = WindowTarget {
            pid: 55,
            window_id: 905,
        };
        let live = std::collections::HashSet::from([905]);
        let tok5 = s
            .promote_watch(w5, other, Some((&live, snap_watermark)))
            .expect("promoted other");
        assert_ne!(tok3, tok5);
        assert!(!s.windows.contains_key(&900));
        assert_eq!(
            s.token_for(concurrent),
            Some(tok_concurrent),
            "newer concurrently promoted token must survive stale CG snapshot"
        );
        assert_eq!(s.token_for(other), Some(tok5));
    }
}
