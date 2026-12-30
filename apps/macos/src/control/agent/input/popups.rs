//! Keeps the pop-ups shown to an agent tied to its next input.

use super::super::Args;
use super::{global, takeover};
use crate::control::off;
use crate::control::server::{ControlError, Reply};
use crate::core::Core;
use crate::mac::{cg, windows};
use crate::model::{DisplayId, Displays, Rect};
use agent_screen_mcp::protocol::ControlMethod;
use gpui::{AsyncApp, Entity};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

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

use agent_screen_model::open_menu::{Aim, Listed, Menu, ReportedPopup};

/// What was on a display as its screenshot was taken: its pop-ups, and the
/// windows a press can reach, front to back.
type Shot = (Vec<Menu>, Vec<Listed>);

/// The parameter that carries the pop-up a click, a press or a drag's
/// press is aimed at from `handle` to the press (`Aimed`). Set by `handle`
/// only.
pub(in crate::control) const AIMED_POPUP: &str = "aimedPopup";

/// The pop-up a press is aimed at: `open_menu::aimed_popup` of the agent's
/// last screenshot, at the press's point.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::control::agent) struct Aimed {
    /// The pop-up's window.
    pub(in crate::control::agent) window: u32,
    /// Where the press goes, in global points, as `press_point` resolved
    /// it for the look that found the pop-up.
    pub(in crate::control::agent) at: (f64, f64),
}

impl Aimed {
    pub(in crate::control::agent) fn to_json(self) -> Value {
        json!({ "window": self.window, "x": self.at.0, "y": self.at.1 })
    }

    /// A refusal based only on a reported frame says nothing about
    /// pop-ups elsewhere in the screenshot.
    pub(in crate::control::agent) fn forget_if_shown(self, id: DisplayId) {
        if shown_aim(id, self.at).is_some_and(|shown| shown.window == self.window) {
            forget_shown(id);
        }
    }
}

/// The pop-up a click, press or drag is aimed at (`AIMED_POPUP`), if any.
pub(in crate::control::agent) fn aimed_popup(p: &Args<'_>) -> Option<Aimed> {
    let aim = super::super::wire::aimed_popup_value(p)?;
    Some(Aimed {
        window: u32::try_from(aim.get("window")?.as_u64()?).ok()?,
        at: (aim.get("x")?.as_f64()?, aim.get("y")?.as_f64()?),
    })
}

/// Where the Agent Pointer is on display `id`, in global points: where a
/// press without coordinates goes.
pub(in crate::control::agent) fn pointer_point(
    core: &Entity<Core>,
    id: DisplayId,
    cx: &mut AsyncApp,
) -> Option<(f64, f64)> {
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
    method: ControlMethod,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Option<(f64, f64)> {
    match super::super::wire::popup_point(method, p) {
        Some((x, y)) => global(core, id, x, y, cx).ok(),
        None if method == ControlMethod::MouseDown => pointer_point(core, id, cx),
        None => None,
    }
}

/// The refusal of a click, press or drag aimed at a pop-up that is no
/// longer at its point, with nothing sent.
pub(in crate::control::agent) fn popup_closed(id: DisplayId, p: &Args<'_>) -> ControlError {
    let (action, coords) = super::super::wire::popup_click_or_drag_point(p);
    let at = match coords {
        Some((x, y)) => format!(
            " at ({}, {})",
            crate::num::round_i64(x),
            crate::num::round_i64(y)
        ),
        None => " under the pointer".into(),
    };
    ControlError::failed(format!(
        "the pop-up on display {id}{at} closed before this {action}, so nothing was sent. Take a screenshot and open the pop-up again. If it closes when the user's front app returns, only Auto and YOLO can keep it open after a real_input click. Check that the pop-up is visible before choosing an item."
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
pub(in crate::control::agent) async fn aimed_at(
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
    tracing::info!(
        "input: a press at {at:?} now finds {hit:?} there, not the pop-up {} it is aimed at; nothing sent",
        aim.window
    );
    aim.forget_if_shown(id);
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
    let closed = Arc::new(closed);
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
pub(in crate::control::agent) const TYPED_UNDER_HOLD: &str = "The app stays in front for the pop-up your real click opened, so results it shows for what you type stay open. Take a screenshot, then choose in the pop-up with a normal click. Return, Escape or Tab end the hold unless a pop-up of the app is still open after them.";

/// Refuse a click or key meant for a menu that closed since the agent's
/// last call. macOS ends an app's open menu at the user's next click or
/// key anywhere, their own screen included, and the agent's input would
/// land on the page under it instead (#48, #79).
async fn menu_still_open(
    id: DisplayId,
    method: ControlMethod,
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
    let action = method.menu_closed_action();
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

/// The pop-up the screenshot showed at the press point, or for a real
/// click, the one the previous input reported there. Refused when it has closed
/// since: the press would land on the window under it (#348). Such an app
/// closes its pop-ups when it leaves the front, as when a grant the
/// Autonomy Mode opened ends. This is the first look; the route that
/// presses looks again as it does (`aimed_at`).
pub(in crate::control::agent) async fn popup_still_open(
    core: &Entity<Core>,
    id: DisplayId,
    method: ControlMethod,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Option<Aimed>, ControlError> {
    // A release aims at nothing, and a point outside the screenshot is
    // the call's own error.
    let Some(at) = press_point(core, id, method, p, cx) else {
        return Ok(None);
    };
    let pixel = if method == ControlMethod::Click && super::super::wire::click_params(p)?.real_input
    {
        Some(super::super::wire::point_xy(p)?)
    } else {
        None
    };
    popup_at(core, id, at, pixel, p, cx).await
}

pub(in crate::control::agent) async fn popup_at(
    core: &Entity<Core>,
    id: DisplayId,
    at: (f64, f64),
    real_pixel: Option<(f64, f64)>,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Option<Aimed>, ControlError> {
    let mut aim = shown_aim(id, at);
    if let Some(pixel) = real_pixel
        && let Some(popup) = popup_report(core, id, cx)
    {
        aim = popup
            .real_click_aim(pixel, aim)
            .map_err(|_| {
                ControlError::failed(format!(
                    "the screenshot and the previous click reported different pop-ups at this point on display {id}, so nothing was sent. Take a fresh screenshot and check the target before clicking again."
                ))
            })?;
    }
    let Some(aim) = aim else {
        return Ok(None);
    };
    let now = off(cx, crate::mac::input::reachable_listed).await;
    check_aim(id, p, aim, at, &now).map(Some)
}

fn shown_aim(id: DisplayId, at: (f64, f64)) -> Option<Aim> {
    SHOWN.with(|m| {
        m.borrow()
            .get(&id)
            .and_then(|shown| agent_screen_model::open_menu::aimed_popup(shown, at))
    })
}

fn check_aim(
    id: DisplayId,
    p: &Args<'_>,
    aim: Aim,
    at: (f64, f64),
    now: &[Listed],
) -> Result<Aimed, ControlError> {
    let target = Aimed {
        window: aim.window,
        at,
    };
    if agent_screen_model::open_menu::aim_holds(&aim, at, now) {
        return Ok(target);
    }
    target.forget_if_shown(id);
    Err(popup_closed(id, p))
}

/// Forget the screenshot after a shown pop-up closes. A reported frame still guards
/// real clicks until the next successful input or `retire_popup_report`.
pub(in crate::control::agent) fn forget_shown(id: DisplayId) {
    SHOWN.with(|m| m.borrow_mut().remove(&id));
}

/// What the last background click on display `id` showed about its app's
/// pop-ups, told once, with the reply that follows the click: a pop-up
/// that opened and closed at once, or one the app put at the user's
/// pointer (ADR 0028). Main thread.
pub(in crate::control::agent) fn add_popup_note(id: DisplayId, result: &mut Value) {
    if let Some(note) = crate::mac::popups::take_note(id) {
        tracing::info!("popups: display {id}: the reply says {note:?}");
        result["popupNote"] = json!(note.text());
    }
}

pub(in crate::control::agent) async fn finish_menu_close(
    core: &Entity<Core>,
    id: DisplayId,
    method: ControlMethod,
    cx: &mut AsyncApp,
) -> Result<(), ControlError> {
    let closed = CLOSED.with(|m| m.borrow_mut().remove(&id).unwrap_or_default());
    until_faded(core, id, closed, cx).await;
    menu_still_open(id, method, cx).await
}

pub(in crate::control::agent) fn open_menus(id: DisplayId) -> Vec<u32> {
    MENUS.with(|m| m.borrow().get(&id).cloned().unwrap_or_default())
}

pub(in crate::control::agent) fn remember_shot(id: DisplayId, shot: Shot) {
    SHOT.with(|s| s.borrow_mut().insert(id, shot));
}

/// Use the exact screenshot pixels named by `describe_popup`, including
/// rounding on scaled displays. The live hit test uses global points.
fn reported_popup(popup: &Value) -> Option<ReportedPopup> {
    let frame = popup.get("frame")?;
    Some(ReportedPopup {
        window: u32::try_from(popup.get("windowId")?.as_u64()?).ok()?,
        frame: Rect::new(
            frame.get("x")?.as_f64()?,
            frame.get("y")?.as_f64()?,
            frame.get("width")?.as_f64()?,
            frame.get("height")?.as_f64()?,
        ),
    })
}

/// A successful input replaces the last snapshot and reported frame.
/// A display reclaimed as a Spare must never inherit the old call's reply.
pub(in crate::control::agent) fn record_input_popup<H>(
    displays: &mut Displays<H>,
    id: DisplayId,
    generation: u64,
    reply: &super::super::Params,
) {
    if displays.is_same_live_display(id, generation)
        && let Some(display) = displays.get_mut(id)
    {
        SHOWN.with(|m| m.borrow_mut().remove(&id));
        display.reported_popup = reply.get("popup").and_then(reported_popup).map(Arc::new);
    }
}

/// The pop-up the last input on display `id` reported, if any.
pub(in crate::control::agent) fn popup_report(
    core: &Entity<Core>,
    id: DisplayId,
    cx: &mut AsyncApp,
) -> Option<Arc<ReportedPopup>> {
    core.read_with(cx, |c, _| c.displays.get(id)?.reported_popup.clone())
}

/// Drop the report a full screenshot the agent asked for has replaced.
/// `before` is the report read before the capture and `shown` the windows
/// read with it. A report made during the capture is newer than the picture
/// and stays, as does one whose pop-up the picture still shows.
pub(in crate::control::agent) fn retire_popup_report<H>(
    displays: &mut Displays<H>,
    id: DisplayId,
    before: &Arc<ReportedPopup>,
    shown: &[Listed],
) {
    if let Some(display) = displays.get_mut(id)
        && display
            .reported_popup
            .as_ref()
            .is_some_and(|report| Arc::ptr_eq(report, before))
        && !agent_screen_model::popup_hold::visible(shown, before.window)
    {
        display.reported_popup = None;
    }
}

pub(in crate::control::agent) async fn update_menus(
    id: DisplayId,
    method: Option<ControlMethod>,
    seen: Vec<u32>,
    held: bool,
    reply: &mut Reply,
    cx: &mut AsyncApp,
) {
    let Some(m) = method.filter(|m| m.updates_menus()) else {
        return;
    };
    // An input may have chosen an item of a menu open before it, which
    // stays on screen a moment (#276). Other calls change no menu.
    let waited = !m.chooses_menu_item() || reply.is_err();
    let before = seen.clone();
    // A screenshot's pop-ups were read as it was taken: what it shows,
    // not what is left once a grant has put the user's front app back
    // (#348).
    let shot = (m == ControlMethod::Screenshot)
        .then(|| SHOT.with(|s| s.borrow_mut().remove(&id)))
        .flatten();
    let menus = match shot {
        Some((menus, windows)) => {
            SHOWN.with(|m| m.borrow_mut().insert(id, windows));
            agent_screen_model::open_menu::open(&menus)
        }
        None => off(cx, move || windows::menus_after_input(id, &before, waited)).await,
    };
    finish_menu_check(id, m, &seen, held, reply, menus);
}

fn finish_menu_check(
    id: DisplayId,
    m: ControlMethod,
    seen: &[u32],
    held: bool,
    reply: &mut Reply,
    menus: Vec<u32>,
) {
    // Under a pop-up's hold, typing is meant for the field the real
    // click focused, as a search box whose results the pop-up shows.
    if m == ControlMethod::Type
        && !held
        && agent_screen_model::open_menu::typed_into_menu(seen, &menus)
        && let Ok(object) = reply
    {
        let note = match object.get("note").and_then(Value::as_str) {
            Some(note) => format!("{note} {TYPED_INTO_MENU}"),
            None => TYPED_INTO_MENU.to_string(),
        };
        object.insert("note".into(), json!(note));
    }
    if m == ControlMethod::ElementAction
        && menus.iter().any(|id| !seen.contains(id))
        && let Ok(object) = reply
    {
        object.insert("menuOpened".into(), Value::Bool(true));
    }
    if m.chooses_menu_item() {
        let closed = agent_screen_model::open_menu::closed_by(seen, &menus);
        CLOSED.with(|m| m.borrow_mut().insert(id, closed));
    }
    MENUS.with(|m| m.borrow_mut().insert(id, menus));
}

#[test]
fn only_a_new_menu_requests_a_display_image() {
    for (menus, opened) in [(vec![1], false), (vec![], false), (vec![1, 2], true)] {
        let mut reply = Ok(serde_json::Map::new());
        finish_menu_check(
            57,
            ControlMethod::ElementAction,
            &[1],
            false,
            &mut reply,
            menus,
        );
        assert_eq!(reply.unwrap().contains_key("menuOpened"), opened);
    }
}

#[test]
fn older_menu_check_cannot_clear_a_newer_reported_popup() {
    let id = 43;
    let mut displays = Displays::default();
    displays.add(id, String::new(), (800.0, 600.0), None, ());
    let generation = displays.live_generation(id).unwrap();
    let mut key = super::super::reply(json!({}));
    record_input_popup(&mut displays, id, generation, key.as_ref().unwrap());
    let mut click = super::super::reply(json!({"popup": {
        "windowId": 2, "frame": {"x": 100, "y": 100, "width": 200, "height": 100}
    }}));
    record_input_popup(&mut displays, id, generation, click.as_ref().unwrap());
    // The key's menu is still fading when the click finishes its check.
    finish_menu_check(id, ControlMethod::Click, &[], false, &mut click, vec![]);
    finish_menu_check(id, ControlMethod::Key, &[1], false, &mut key, vec![]);
    let popup = displays.get(id).unwrap().reported_popup.as_ref();
    assert_eq!(popup.map(|p| p.window), Some(2));
}

#[test]
fn an_old_input_cannot_clear_the_reclaimed_displays_popup() {
    let id = 44;
    let mut displays = Displays::default();
    displays.add(id, String::new(), (800.0, 600.0), None, ());
    let old = displays.live_generation(id).unwrap();
    displays.remove(id).unwrap();
    displays.add(id, String::new(), (800.0, 600.0), None, ());
    let display = displays.get_mut(id).unwrap();
    let popup = Arc::new(ReportedPopup {
        window: 3,
        frame: Rect::new(100.0, 100.0, 200.0, 100.0),
    });
    display.reported_popup = Some(popup.clone());
    record_input_popup(&mut displays, id, old, &super::super::Params::new());
    assert_eq!(displays.get(id).unwrap().reported_popup, Some(popup));
}

#[test]
fn refusing_a_reported_panel_keeps_the_screenshot_guard_for_another_panel() {
    let id = 42;
    let main = Listed {
        window: 1,
        pid: 7,
        layer: 0,
        alpha: 1.0,
        bounds: Rect::new(0.0, 0.0, 800.0, 600.0),
    };
    let reported = ReportedPopup {
        window: 2,
        frame: Rect::new(100.0, 100.0, 200.0, 100.0),
    };
    let other = Listed {
        window: 3,
        bounds: Rect::new(400.0, 100.0, 200.0, 100.0),
        ..main
    };
    SHOWN.with(|m| m.borrow_mut().insert(id, vec![other, main]));
    let click = |at: (f64, f64), button: &str, now: &[Listed]| {
        let params = json!({"x": at.0, "y": at.1, "button": button, "realInput": true});
        let p = Args::new(params.as_object().unwrap());
        let aim = reported.real_click_aim(at, shown_aim(id, at)).unwrap();
        aim.map(|a| check_aim(id, &p, a, at, now)).transpose()
    };
    assert!(click((150.0, 150.0), "right", &[other, main]).is_err());
    assert!(click((450.0, 150.0), "left", &[main]).is_err());
}

/// A settings window over its app's larger window, so it has a pop-up's
/// shape itself, and the menu its pop-up button opens over the button.
#[cfg(test)]
mod reopen {
    use super::*;
    use agent_screen_model::open_menu::{ConflictingPopups, MENU_LAYER};

    const BUTTON: (f64, f64) = (824.0, 369.0);
    const MAIN: Listed = Listed {
        window: 1,
        pid: 7,
        layer: 0,
        alpha: 1.0,
        bounds: Rect::new(0.0, 0.0, 1100.0, 760.0),
    };
    const SETTINGS: Listed = Listed {
        window: 2,
        bounds: Rect::new(300.0, 200.0, 640.0, 438.0),
        ..MAIN
    };
    const MENU: Listed = Listed {
        window: 3,
        layer: MENU_LAYER,
        bounds: Rect::new(798.0, 348.0, 157.0, 82.0),
        ..MAIN
    };

    fn open_menu(displays: &mut Displays<()>, id: DisplayId) {
        let generation = displays.live_generation(id).unwrap();
        let click = json!({"popup": {
            "windowId": MENU.window,
            "frame": {"x": 798, "y": 348, "width": 157, "height": 82}
        }});
        record_input_popup(displays, id, generation, click.as_object().unwrap());
    }

    fn display_with_menu(id: DisplayId) -> Displays<()> {
        let mut displays = Displays::default();
        displays.add(id, String::new(), (1152.0, 800.0), None, ());
        open_menu(&mut displays, id);
        displays
    }

    fn report(displays: &Displays<()>, id: DisplayId) -> Option<Arc<ReportedPopup>> {
        displays.get(id).unwrap().reported_popup.clone()
    }

    /// What `popup_at` decides for a real click on the button.
    fn click(
        displays: &Displays<()>,
        id: DisplayId,
        shown: &[Listed],
        now: &[Listed],
    ) -> Result<bool, ConflictingPopups> {
        let mut aim = agent_screen_model::open_menu::aimed_popup(shown, BUTTON);
        if let Some(popup) = report(displays, id) {
            aim = popup.real_click_aim(BUTTON, aim)?;
        }
        Ok(aim.is_none_or(|aim| agent_screen_model::open_menu::aim_holds(&aim, BUTTON, now)))
    }

    #[test]
    fn a_fresh_screenshot_without_the_menu_lets_its_button_open_it_again() {
        let id = 45;
        for windows in [&[SETTINGS, MAIN][..], &[SETTINGS][..]] {
            let mut displays = display_with_menu(id);
            // The menu closed and the agent has no newer picture.
            assert_ne!(click(&displays, id, windows, windows), Ok(true));
            let before = report(&displays, id).unwrap();
            retire_popup_report(&mut displays, id, &before, windows);
            assert_eq!(click(&displays, id, windows, windows), Ok(true));
        }
    }

    #[test]
    fn a_menu_the_screenshot_still_shows_keeps_its_guard() {
        let id = 46;
        let mut displays = display_with_menu(id);
        let before = report(&displays, id).unwrap();
        let fading = Listed { alpha: 0.4, ..MENU };
        for menu in [MENU, fading] {
            retire_popup_report(&mut displays, id, &before, &[menu, SETTINGS, MAIN]);
            assert!(report(&displays, id).is_some());
        }
        let shown = [MENU, SETTINGS, MAIN];
        let replaced = Listed { window: 4, ..MENU };
        assert_eq!(click(&displays, id, &shown, &shown), Ok(true));
        assert_eq!(click(&displays, id, &shown, &[SETTINGS, MAIN]), Ok(false));
        assert_eq!(
            click(&displays, id, &shown, &[replaced, SETTINGS, MAIN]),
            Ok(false)
        );
    }

    #[test]
    fn a_late_screenshot_keeps_the_report_of_a_newer_click() {
        let id = 47;
        let mut displays = display_with_menu(id);
        let before = report(&displays, id).unwrap();
        // The app shows the same window at the same place again.
        open_menu(&mut displays, id);
        retire_popup_report(&mut displays, id, &before, &[SETTINGS, MAIN]);
        assert!(report(&displays, id).is_some());
        // A display made again under the same id.
        displays.remove(id).unwrap();
        displays.add(id, String::new(), (1152.0, 800.0), None, ());
        open_menu(&mut displays, id);
        retire_popup_report(&mut displays, id, &before, &[SETTINGS, MAIN]);
        assert!(report(&displays, id).is_some());
    }
}
