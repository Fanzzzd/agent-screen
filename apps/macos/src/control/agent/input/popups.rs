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
    /// The pop-up menus open on each display after the agent's last call that
    /// was no screenshot, and when that was (`tick`).
    static MENUS: std::cell::RefCell<std::collections::HashMap<DisplayId, (u64, Vec<u32>)>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
    /// The pop-up menus the agent's last input on each display closed,
    /// which may still be fading out.
    static CLOSED: std::cell::RefCell<std::collections::HashMap<DisplayId, Vec<u32>>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
    static SHOTS: std::cell::RefCell<std::collections::HashMap<DisplayId, Shots>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

use agent_screen_model::open_menu::{Aim, Framed, Listed, Menu, ReportedPopup};

/// A screenshot as it begins.
pub(in crate::control::agent) struct ShotStart {
    lifetime: u64,
    began: u64,
    /// Whether its caller names the pictures it has.
    named: bool,
    /// Whether it shows the whole display. A zoom only adds to the pictures
    /// before it.
    whole: bool,
    /// Whether it says where a reported pop-up is now: a whole one the agent
    /// asked for, not one that came with an action.
    full: bool,
}

impl ShotStart {
    /// None for a display that ended. `named` is whether the caller names the
    /// pictures it has, `whole` whether the picture is of the whole display,
    /// and `settled` whether it follows an action, whose reply reports a pop-up.
    pub(in crate::control::agent) fn new<H>(
        displays: &Displays<H>,
        id: DisplayId,
        named: bool,
        whole: bool,
        settled: bool,
    ) -> Option<Self> {
        let lifetime = displays.live_generation(id)?;
        SHOTS.with(|m| m.borrow_mut().retain(|id, _| displays.get(*id).is_some()));
        Some(Self {
            lifetime,
            began: tick(),
            named,
            whole,
            full: whole && !settled,
        })
    }
}

/// A screenshot's open menus, and the windows a press could reach, front to
/// back, as it was taken.
struct Shot {
    id: u64,
    start: ShotStart,
    menus: Vec<u32>,
    windows: Vec<Listed>,
}

/// A display's newest screenshots, oldest first. A call names those it was
/// made with, and is checked against them alone, whatever other calls saw or
/// did since.
#[derive(Default)]
struct Shots {
    list: VecDeque<Shot>,
    /// What a caller that names none has, until its next input: the last whole
    /// one it took and the zooms since, after the display's lifetime.
    unnamed: (u64, Vec<u64>),
    /// When the last input succeeded (`tick`).
    input: u64,
}

const SHOTS_MAX: usize = 16;

impl Shots {
    /// The pictures a call was made with. None when one is not here.
    fn named(&self, lifetime: Option<u64>, saw: Option<&[u64]>) -> Option<Vec<&Shot>> {
        let find = |id: &u64| {
            let mut live = self.list.iter();
            live.find(|shot| shot.id == *id && Some(shot.start.lifetime) == lifetime)
        };
        let (of, unnamed) = &self.unnamed;
        let unnamed = if lifetime == Some(*of) {
            &unnamed[..]
        } else {
            &[]
        };
        saw.unwrap_or(unnamed).iter().map(find).collect()
    }

    /// Whether `named` alone guard a click at `at`, and no longer the pop-up
    /// the last input reported: a full one since then says where that is, or
    /// that it is gone, and no other picture has it at another place. A caller
    /// that names no picture may not have the full one, so that has to show
    /// the pop-up at the point.
    fn settle(&self, named: &[&Shot], popup: ReportedPopup, at: (f64, f64)) -> bool {
        use agent_screen_model::open_menu::{aimed_popup, same_frame};
        let place = |shot: &&Shot| {
            let mut windows = shot.windows.iter();
            windows
                .find(|w| w.window == popup.window && w.alpha > 0.0)
                .map(|w| w.bounds)
        };
        let counts = |shot: &&Shot| {
            shot.start.named
                || aimed_popup(&shot.windows, at).is_some_and(|aim| aim.window == popup.window)
        };
        let (full, other): (Vec<&Shot>, Vec<&Shot>) = named
            .iter()
            .partition(|shot| shot.start.full && shot.start.began > self.input);
        full.iter().any(counts)
            && other.iter().filter_map(place).all(|seen| {
                let mut places = full.iter().filter_map(place);
                places.any(|place| same_frame(&place, &seen))
            })
    }
}

/// The parameter that carries the pop-up a click, a press or a drag's
/// press is aimed at from `handle` to the press (`Aimed`). Set by `handle`
/// only.
pub(in crate::control) const AIMED_POPUP: &str = "aimedPopup";

/// The pop-up a press is aimed at: `open_menu::aimed_popup` of a screenshot
/// its call was made with, at the press's point.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::control::agent) struct Aimed {
    /// The pop-up, with its frame as the agent saw it.
    pub(in crate::control::agent) popup: Framed,
    /// Where the press goes, in global points, as `press_point` resolved
    /// it for the look that found the pop-up.
    pub(in crate::control::agent) at: (f64, f64),
}

impl Aimed {
    pub(in crate::control::agent) fn to_json(self) -> Value {
        let (window, b) = self.popup;
        json!({
            "window": window,
            "x": self.at.0,
            "y": self.at.1,
            "bounds": [b.x, b.y, b.width, b.height],
        })
    }
}

/// The pop-up a click, press or drag is aimed at (`AIMED_POPUP`), if any.
pub(in crate::control::agent) fn aimed_popup(p: &Args<'_>) -> Option<Aimed> {
    let aim = super::super::wire::aimed_popup_value(p)?;
    let bound = |i: usize| aim.get("bounds")?.get(i)?.as_f64();
    Some(Aimed {
        popup: (
            u32::try_from(aim.get("window")?.as_u64()?).ok()?,
            Rect::new(bound(0)?, bound(1)?, bound(2)?, bound(3)?),
        ),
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
    let hit = off(cx, move || crate::mac::input::press_hit_at(at)).await;
    if agent_screen_model::open_menu::press_reaches(aim.popup, hit) {
        return Ok(());
    }
    tracing::info!(
        "input: a press at {at:?} now finds {hit:?} there, not the pop-up {:?} it is aimed at; nothing sent",
        aim.popup
    );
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
    saw: Option<&[u64]>,
    cx: &mut AsyncApp,
) -> Result<(), ControlError> {
    let seen = open_menus(id, saw);
    if seen.is_empty() {
        return Ok(());
    }
    let listed = off(cx, move || windows::menus_on(id)).await;
    if agent_screen_model::open_menu::input_may_go(&seen, &listed) {
        return Ok(());
    }
    remember_menus(id, agent_screen_model::open_menu::open(&listed));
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
    let saw = super::super::wire::saw_shots_arg(p);
    let Some(Guards { mut aims, reported }) =
        core.read_with(cx, |c, _| guards(&c.displays, id, saw.as_deref(), at))
    else {
        return Err(unknown_picture(id));
    };
    if let Some((pixel, popup)) = real_pixel.zip(reported) {
        let scale = super::super::screenshot::display_scale(core, id, cx);
        let area = cg::display_bounds(id);
        aims = aims
            .into_iter()
            .map(|aim| popup.real_click_aim(pixel, aim, area, scale))
            .collect::<Result<_, _>>()
            .map_err(|_| {
                ControlError::failed(format!(
                    "the screenshot and the previous click reported different pop-ups at this point on display {id}, or the same one at different places, so nothing was sent. Take a fresh screenshot of the whole display and check the target before clicking again."
                ))
            })?;
    }
    if aims.iter().all(Option::is_none) {
        return Ok(None);
    }
    let now = off(cx, crate::mac::input::reachable_listed)
        .await
        .unwrap_or_default();
    check_aims(id, p, &aims, at, &now)
}

/// The refusal of an input whose call was made with a picture that says
/// nothing of the pop-ups in it.
fn unknown_picture(id: DisplayId) -> ControlError {
    ControlError::failed(format!(
        "Agent Screen doesn't know what was open on display {id} in the screenshot this action is based on, so nothing was sent for it. Take a screenshot and try again."
    ))
}

/// What a call's own screenshots guard its press at a point against.
struct Guards {
    /// What each of them showed there, at least one.
    aims: Vec<Option<Aim>>,
    /// The pop-up the last input reported, unless they settle where it is.
    reported: Option<ReportedPopup>,
}

/// The guards of a call made with pictures `saw`. None when it is not known
/// what one of them showed.
fn guards<H>(
    displays: &Displays<H>,
    id: DisplayId,
    saw: Option<&[u64]>,
    at: (f64, f64),
) -> Option<Guards> {
    SHOTS.with(|m| {
        let (all, none) = (m.borrow(), Shots::default());
        let shots = all.get(&id).unwrap_or(&none);
        let named = shots.named(displays.live_generation(id), saw)?;
        let aim = |shot: &&Shot| agent_screen_model::open_menu::aimed_popup(&shot.windows, at);
        let mut aims: Vec<_> = named.iter().map(aim).collect();
        if aims.is_empty() {
            aims.push(None);
        }
        let reported = displays.get(id).and_then(|display| display.reported_popup);
        Some(Guards {
            aims,
            reported: reported.filter(|popup| !shots.settle(&named, *popup, at)),
        })
    })
}

/// Every pop-up the click can be aimed at must still be there. Two at one
/// point never are, so then the click is refused.
fn check_aims(
    id: DisplayId,
    p: &Args<'_>,
    aims: &[Option<Aim>],
    at: (f64, f64),
    now: &[Listed],
) -> Result<Option<Aimed>, ControlError> {
    let mut target = None;
    for aim in aims.iter().flatten() {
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
        popup: (aim.window, aim.bounds),
        at,
    };
    if agent_screen_model::open_menu::aim_holds(&aim, at, now) {
        return Ok(target);
    }
    Err(popup_closed(id, p))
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
    saw: Option<&[u64]>,
    cx: &mut AsyncApp,
) -> Result<(), ControlError> {
    let known = |c: &Core| guards(&c.displays, id, saw, (0.0, 0.0)).is_some();
    if !core.read_with(cx, |c, _| known(c)) {
        return Err(unknown_picture(id));
    }
    let closed = CLOSED.with(|m| m.borrow_mut().remove(&id).unwrap_or_default());
    until_faded(core, id, closed, cx).await;
    menu_still_open(id, method, saw, cx).await
}

/// The menus open for a call made with pictures `saw`: what those show that
/// began after the last other call, which a whole one replaces.
pub(in crate::control::agent) fn open_menus(id: DisplayId, saw: Option<&[u64]>) -> Vec<u32> {
    let (checked, mut open) = MENUS.with(|m| m.borrow().get(&id).cloned().unwrap_or_default());
    SHOTS.with(|m| {
        let all = m.borrow();
        let Some(shots) = all.get(&id) else {
            return open;
        };
        let saw = saw.unwrap_or(&shots.unnamed.1);
        let has = |shot: &&Shot| saw.contains(&shot.id) && shot.start.began > checked;
        if shots.list.iter().filter(has).any(|shot| shot.start.whole) {
            open.clear();
        }
        open.extend(shots.list.iter().filter(has).flat_map(|shot| &shot.menus));
        open
    })
}

fn remember_menus(id: DisplayId, open: Vec<u32>) {
    MENUS.with(|m| m.borrow_mut().insert(id, (tick(), open)));
}

/// Number a screenshot, and keep what it showed for the calls made with it:
/// its pop-ups, and the windows a press can reach. When `WindowServer` did not
/// say one of the two, or the display ended, it only gets its number, and an
/// input whose call names it is refused (`unknown_picture`).
pub(in crate::control::agent) fn remember_shot(
    display: DisplayId,
    start: Option<ShotStart>,
    menus: Option<Vec<Menu>>,
    windows: Option<Vec<Listed>>,
) -> u64 {
    let id = tick();
    let Some(start) = start else { return id };
    SHOTS.with(|m| {
        let mut shots = m.borrow_mut();
        let shots = shots.entry(display).or_default();
        if !start.named {
            let (of, unnamed) = &mut shots.unnamed;
            if start.whole || *of != start.lifetime {
                unnamed.clear();
            }
            *of = start.lifetime;
            // One more number than `list` can hold: one of them is never found,
            // so input is refused, even if that picture has no window list.
            if unnamed.len() <= SHOTS_MAX {
                unnamed.push(id);
            }
        }
        let Some((menus, windows)) = menus.zip(windows) else {
            return;
        };
        if shots.list.len() == SHOTS_MAX {
            shots.list.pop_front();
        }
        shots.list.push_back(Shot {
            id,
            start,
            menus: agent_screen_model::open_menu::open(&menus),
            windows,
        });
    });
    id
}

/// The order of screenshots, inputs and menu checks. Counts from the time in
/// microseconds, so a client that outlives this app never names a picture of
/// the next one, and JSON numbers hold it exactly.
fn tick() -> u64 {
    static NEXT: std::sync::LazyLock<AtomicU64> = std::sync::LazyLock::new(|| {
        let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        AtomicU64::new(since.map_or(1, |t| u64::try_from(t.as_micros()).unwrap_or(1)))
    });
    NEXT.fetch_add(1, Ordering::Relaxed)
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

/// A successful input replaces the reported frame, and outdates what earlier
/// screenshots say of it.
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
        SHOTS.with(|m| {
            let mut shots = m.borrow_mut();
            let shots = shots.entry(id).or_default();
            (shots.input, shots.unnamed) = (tick(), <_>::default());
        });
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
    remember_menus(id, menus);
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
fn a_reported_panel_and_the_one_the_screenshot_shows_both_guard() {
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
    let shown = [other, main];
    let click = |at: (f64, f64), button: &str, now: &[Listed]| {
        let params = json!({"x": at.0, "y": at.1, "button": button, "realInput": true});
        let p = Args::new(params.as_object().unwrap());
        let shown = agent_screen_model::open_menu::aimed_popup(&shown, at);
        let aim = reported.real_click_aim(at, shown, main.bounds, 1.0);
        check_aims(id, &p, &[aim.unwrap()], at, now)
    };
    assert!(click((150.0, 150.0), "right", &[other, main]).is_err());
    assert!(click((450.0, 150.0), "left", &[main]).is_err());
}

#[cfg(test)]
#[path = "popups_shot_tests.rs"]
mod shot_tests;
