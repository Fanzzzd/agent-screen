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
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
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
    /// (`open_menu::aimed_popup`). Several, by serial, when it took some at
    /// once: the click can be aimed at any of them.
    static SHOWN: std::cell::RefCell<std::collections::HashMap<DisplayId, Shown>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
    /// Each display's screenshots its caller is not known to have.
    static SHOTS: std::cell::RefCell<std::collections::HashMap<DisplayId, Shots>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

use agent_screen_model::open_menu::{Aim, ConflictingPopups, Listed, Menu, ReportedPopup};

/// The windows of each of some screenshots, by serial.
type Shown = Vec<(u64, Vec<Listed>)>;

/// What a display was like as a screenshot of it began.
pub(in crate::control::agent) struct ShotStart {
    lifetime: u64,
    inputs: u64,
    retires: bool,
}

impl ShotStart {
    /// None for a display that ended. `retires` says whether the picture ends
    /// the guard of a reported pop-up it does not show.
    pub(in crate::control::agent) fn new<H>(
        displays: &Displays<H>,
        id: DisplayId,
        retires: bool,
    ) -> Option<Self> {
        Some(Self {
            lifetime: displays.live_generation(id)?,
            inputs: displays.get(id)?.inputs,
            retires,
        })
    }
}

/// A screenshot's pop-ups, and the windows a press could reach, front to
/// back, as it was taken.
struct Shot {
    serial: u64,
    start: ShotStart,
    menus: Vec<Menu>,
    windows: Vec<Listed>,
}

/// How many screenshots of a display wait to be named: those of cancelled
/// calls never are.
const SHOTS_MAX: usize = 16;

#[derive(Default)]
struct Shots {
    /// Oldest first.
    waiting: VecDeque<Shot>,
    /// The newest one dropped to keep to `SHOTS_MAX`.
    dropped: u64,
    /// The newest one its caller has.
    newest: u64,
}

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
    /// The pop-up's frame as the agent saw it, in global points.
    pub(in crate::control::agent) bounds: Rect,
}

impl Aimed {
    pub(in crate::control::agent) fn to_json(self) -> Value {
        let b = self.bounds;
        json!({
            "window": self.window,
            "x": self.at.0,
            "y": self.at.1,
            "bounds": [b.x, b.y, b.width, b.height],
        })
    }

    /// A refusal based only on a reported frame says nothing about
    /// pop-ups elsewhere in the screenshot.
    pub(in crate::control::agent) fn forget_if_shown(self, id: DisplayId) {
        if shown_aims(id, self.at)
            .iter()
            .any(|shown| shown.window == self.window)
        {
            forget_shown(id);
        }
    }
}

/// The pop-up a click, press or drag is aimed at (`AIMED_POPUP`), if any.
pub(in crate::control::agent) fn aimed_popup(p: &Args<'_>) -> Option<Aimed> {
    let aim = super::super::wire::aimed_popup_value(p)?;
    let bound = |i: usize| aim.get("bounds")?.get(i)?.as_f64();
    Some(Aimed {
        window: u32::try_from(aim.get("window")?.as_u64()?).ok()?,
        at: (aim.get("x")?.as_f64()?, aim.get("y")?.as_f64()?),
        bounds: Rect::new(bound(0)?, bound(1)?, bound(2)?, bound(3)?),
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
        "the pop-up on display {id}{at} closed before this {action}, or moved or changed size, so nothing was sent. Take a screenshot and open the pop-up again. If it closes when the user's front app returns, only Auto and YOLO can keep it open after a real_input click. Check that the pop-up is visible before choosing an item."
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
    let (hit, frame) = off(cx, move || {
        (
            crate::mac::input::press_hit_at(at),
            crate::mac::input::reachable_listed()
                .unwrap_or_default()
                .into_iter()
                .find(|w| w.window == aim.window)
                .map(|w| w.bounds),
        )
    })
    .await;
    if agent_screen_model::open_menu::press_reaches(aim.window, hit)
        && frame.is_some_and(|frame| agent_screen_model::open_menu::same_frame(&frame, &aim.bounds))
    {
        return Ok(());
    }
    tracing::info!(
        "input: a press at {at:?} now finds {hit:?} there, and the pop-up {} it is aimed at is at {frame:?}; nothing sent",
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
    let mut aims = shown_aims(id, at);
    if let Some(pixel) = real_pixel
        && let Some(popup) = core.read_with(cx, |c, _| c.displays.get(id)?.reported_popup)
    {
        let scale = super::super::screenshot::display_scale(core, id, cx);
        aims = reported_aims(popup, pixel, &aims, cg::display_bounds(id), scale)
            .map_err(|_| {
                ControlError::failed(format!(
                    "the screenshot and the previous click reported different pop-ups at this point on display {id}, so nothing was sent. Take a fresh screenshot and check the target before clicking again."
                ))
            })?;
    }
    if aims.is_empty() {
        return Ok(None);
    }
    let now = off(cx, crate::mac::input::reachable_listed)
        .await
        .unwrap_or_default();
    check_aims(id, p, &aims, at, &now)
}

/// The pop-ups the agent's screenshots showed at `at`: one at most from each.
fn shown_aims(id: DisplayId, at: (f64, f64)) -> Vec<Aim> {
    SHOWN.with(|m| {
        let shown = m.borrow();
        let shots = shown.get(&id).into_iter().flatten();
        shots
            .filter_map(|(_, windows)| agent_screen_model::open_menu::aimed_popup(windows, at))
            .collect()
    })
}

/// `shown` with the pop-up a real click at `pixel` reported.
fn reported_aims(
    popup: ReportedPopup,
    pixel: (f64, f64),
    shown: &[Aim],
    area: Rect,
    scale: f64,
) -> Result<Vec<Aim>, ConflictingPopups> {
    if shown.is_empty() {
        let aim = popup.real_click_aim(pixel, None, area, scale)?;
        return Ok(aim.into_iter().collect());
    }
    for aim in shown {
        popup.real_click_aim(pixel, Some(*aim), area, scale)?;
    }
    Ok(shown.to_vec())
}

/// Every pop-up the click can be aimed at must still be there. Two at one
/// point never are, so then the click is refused.
fn check_aims(
    id: DisplayId,
    p: &Args<'_>,
    aims: &[Aim],
    at: (f64, f64),
    now: &[Listed],
) -> Result<Option<Aimed>, ControlError> {
    let mut target = None;
    for aim in aims {
        target = Some(check_aim(id, p, *aim, at, now)?);
    }
    Ok(target)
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
        bounds: aim.bounds,
    };
    if agent_screen_model::open_menu::aim_holds(&aim, at, now) {
        return Ok(target);
    }
    target.forget_if_shown(id);
    Err(popup_closed(id, p))
}

/// Forget the screenshot after a shown pop-up closes. A reported frame still guards
/// real clicks until the next successful input or `confirm_shots`.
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

/// Keep a screenshot until `confirm_shot` or `shot_sent`, and number it.
/// None when `WindowServer` did not say what was on the display (`listed`,
/// its pop-ups and the windows a press can reach) or the display ended.
pub(in crate::control::agent) fn remember_shot(
    id: DisplayId,
    start: Option<ShotStart>,
    listed: Option<(Vec<Menu>, Vec<Listed>)>,
) -> Option<u64> {
    let (start, (menus, windows)) = start.zip(listed)?;
    let serial = next_serial();
    let shot = Shot {
        serial,
        start,
        menus,
        windows,
    };
    SHOTS.with(|m| {
        let mut shots = m.borrow_mut();
        let shots = shots.entry(id).or_default();
        shots.waiting.push_back(shot);
        if shots.waiting.len() > SHOTS_MAX
            && let Some(oldest) = shots.waiting.pop_front()
        {
            shots.dropped = oldest.serial;
        }
    });
    Some(serial)
}

/// Counts from the time in microseconds, so a client that outlives this app
/// never names a picture of the next one, and JSON numbers hold it exactly.
fn next_serial() -> u64 {
    static NEXT: std::sync::LazyLock<AtomicU64> = std::sync::LazyLock::new(|| {
        let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        AtomicU64::new(since.map_or(1, |t| u64::try_from(t.as_micros()).unwrap_or(1)))
    });
    NEXT.fetch_add(1, Ordering::Relaxed)
}

impl Shots {
    /// The pictures named by `serials`, oldest first.
    fn take(&mut self, serials: &[u64]) -> VecDeque<Shot> {
        let (named, waiting) = std::mem::take(&mut self.waiting)
            .into_iter()
            .partition(|shot| serials.contains(&shot.serial));
        self.waiting = waiting;
        named
    }
}

/// Picture `serial` went to a client that does not say which pictures it has:
/// it counts as seen, and a reported pop-up keeps its guard.
pub(in crate::control::agent) fn shot_sent(id: DisplayId, serial: u64) {
    SHOTS.with(|m| {
        let mut shots = m.borrow_mut();
        let shots = shots.entry(id).or_default();
        for shot in shots.take(&[serial]) {
            shots.newest = serial;
            remember_menus(id, &shot.menus);
            aim_at(id, vec![(serial, shot.windows)]);
        }
    });
}

fn remember_menus(id: DisplayId, menus: &[Menu]) {
    let open = agent_screen_model::open_menu::open(menus);
    MENUS.with(|m| m.borrow_mut().insert(id, open));
}

fn aim_at(id: DisplayId, shown: Shown) {
    SHOWN.with(|m| m.borrow_mut().insert(id, shown));
}

/// The caller of `method` has pictures `serials` of display `id`. Refused when
/// what it is aimed at is not known.
pub(in crate::control::agent) fn saw_shots(
    core: &Entity<Core>,
    id: DisplayId,
    method: Option<ControlMethod>,
    serials: &[u64],
    cx: &mut AsyncApp,
) -> Result<(), ControlError> {
    let known = core.update(cx, |c, _| confirm_shots(&mut c.displays, id, serials));
    if known || !method.is_some_and(ControlMethod::checks_aimed_popup) {
        return Ok(());
    }
    Err(ControlError::failed(format!(
        "too many screenshots of display {id} were taken at once to tell what this action is aimed at, so nothing was sent. Take one screenshot and try again."
    )))
}

/// The caller has pictures `serials` of display `id`: its next click is aimed
/// at what one of them shows. The newest says which menus are open, and a
/// reported pop-up that none of them shows is gone. An input after a picture
/// began outdates what it says of both.
///
/// False when one of them was dropped unnamed, so what the click is aimed at
/// is not known.
fn confirm_shots<H>(displays: &mut Displays<H>, id: DisplayId, serials: &[u64]) -> bool {
    let mut shown = SHOWN.with(|m| m.borrow().get(&id).cloned().unwrap_or_default());
    SHOTS.with(|m| {
        let mut shots = m.borrow_mut();
        let shots = shots.entry(id).or_default();
        let known = serials
            .iter()
            .all(|serial| *serial > shots.dropped || shown.iter().any(|(seen, _)| seen == serial));
        let mut named = shots.take(serials);
        named.retain(|shot| displays.is_same_live_display(id, shot.start.lifetime));
        let Some(display) = displays.get_mut(id).filter(|_| !named.is_empty()) else {
            return known;
        };
        let oldest = serials.iter().min().copied().unwrap_or_default();
        shown.retain(|(seen, _)| *seen >= oldest);
        let mut retires = false;
        for shot in named {
            if shot.serial > shots.newest {
                shots.newest = shot.serial;
                if shot.start.inputs == display.inputs {
                    remember_menus(id, &shot.menus);
                    retires |= shot.start.retires;
                }
            }
            shown.push((shot.serial, shot.windows));
        }
        if retires
            && display.reported_popup.is_some_and(|popup| {
                !shown.iter().any(|(_, windows)| {
                    agent_screen_model::popup_hold::visible(windows, popup.window)
                })
            })
        {
            display.reported_popup = None;
        }
        aim_at(id, shown);
        known
    })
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
        display.inputs += 1;
        display.reported_popup = reply.get("popup").and_then(reported_popup);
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
    let menus = off(cx, move || windows::menus_after_input(id, &before, waited)).await;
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
    let popup = displays.get(id).unwrap().reported_popup;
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
    let popup = ReportedPopup {
        window: 3,
        frame: Rect::new(100.0, 100.0, 200.0, 100.0),
    };
    display.reported_popup = Some(popup);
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
    aim_at(id, vec![(1, vec![other, main])]);
    let click = |at: (f64, f64), button: &str, now: &[Listed]| {
        let params = json!({"x": at.0, "y": at.1, "button": button, "realInput": true});
        let p = Args::new(params.as_object().unwrap());
        let aims = reported_aims(reported, at, &shown_aims(id, at), main.bounds, 1.0).unwrap();
        check_aims(id, &p, &aims, at, now)
    };
    assert!(click((150.0, 150.0), "right", &[other, main]).is_err());
    assert!(click((450.0, 150.0), "left", &[main]).is_err());
}

#[cfg(test)]
#[path = "popups_shot_tests.rs"]
mod shot_tests;
