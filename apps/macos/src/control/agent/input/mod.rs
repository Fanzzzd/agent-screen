//! Pointer routing and held input on a display.

pub(super) mod click;
pub(super) mod drag_route;
pub(super) mod hold_key;
pub(super) mod keyboard;
pub(super) mod keyboard_borrow;
pub(super) mod mouse;
pub(super) mod popups;

use self::drag_route::{modifier_bits, web_route};
use self::keyboard::{app_busy, forwarder_stopped, key_action, type_action};
use self::mouse::click_action;
use self::popups::Aimed;
use super::displays::lifetime::{display, input_display};
use super::user_display::{
    display_binding, display_size, hit_user_display_at, live_user_display_guard,
    queued_direct_input,
};
use super::{Args, reply};
use crate::control::off;
use crate::control::server::{ControlError, Reply};
use crate::core::Core;
use crate::mac::devtools::Route;
use crate::mac::windows::Grab;
use crate::mac::{cg, devtools};
use crate::model::{DEFAULT_SIZE, DisplayId, Rect, WindowId, WindowTarget, shot_scale};
use crate::numbers::{Delivery, Sent};
use agent_screen_model::{held, real_click};
use gpui::{AsyncApp, Entity};
use serde_json::{Value, json};

/// Outcome of an extracted `handle_one` arm: preserves the exact control flow
/// of inline arms with respect to `handle_one`'s trailing `agent_acted` refresh
/// (ADR 0007).
pub(super) enum Arm {
    /// Arm completed via its tail expression; `handle_one` refreshes
    /// `agent_acted` before encoding the reply.
    Finish(Result<Value, ControlError>),
    /// Arm returned early (`return reply(...)`, `queued_click`, `queued_drag`,
    /// `pipe_drag`, `through_input_method`, `shared_app::...`); `handle_one`
    /// returns directly and skips the trailing `agent_acted` refresh.
    Early(Reply),
}

pub(in crate::control) use crate::mac::input::RunStop;

/// Run a queued click, key or type call again (`front_queue`), up to `stop`:
/// a click for an element action only while `named` still is what the agent
/// saw.
pub(in crate::control) async fn replay(
    core: &Entity<Core>,
    connection: u64,
    method: agent_screen_model::input_queue::FrontMethod,
    p: &Args<'_>,
    named: Option<crate::mac::ax::Named>,
    stop: &RunStop,
    cx: &mut AsyncApp,
) -> Reply {
    use agent_screen_model::input_queue::FrontMethod;
    let stop = Some(stop);
    let acted = super::wire::opt_display_id(p);
    let refresh = || {
        if let Some(id) = acted {
            crate::mac::catch::agent_acted(id);
        }
    };
    // An action that ends without an `Arm` ended before its input, unless
    // its error says otherwise.
    let arm = match method {
        // Boxed: a click with real_input waits in the Input Queue too.
        FrontMethod::Click => Box::pin(click_action(core, connection, p, named, stop, cx)).await,
        FrontMethod::Type => Box::pin(type_action(core, connection, p, stop, cx)).await,
        FrontMethod::Key => Box::pin(key_action(core, connection, p, stop, cx)).await,
    };
    finish_arm(arm.map_err(ControlError::before_input), refresh)
}

pub(super) fn finish_arm(arm: Result<Arm, ControlError>, on_finish: impl FnOnce()) -> Reply {
    match arm? {
        Arm::Finish(result) => {
            on_finish();
            result.and_then(reply)
        }
        Arm::Early(reply) => reply,
    }
}

/// Refuse agent pointer input at `at` on `id` if the visibly topmost window
/// there is recorded on another display, naming that holder instead of
/// operating its window or clicking through to a hidden window below (`M2`).
pub(super) async fn guard_agent_point(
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
pub(super) async fn guard_prompt_point(
    id: DisplayId,
    at: (f64, f64),
    cx: &mut AsyncApp,
) -> Result<(), ControlError> {
    let Some(prompt) = off(cx, move || {
        let prompt = crate::mac::alerts::prompt_at(at)?;
        let moved = crate::mac::alerts::send_home(&[id]);
        tracing::info!("refused an agent's press on the system prompt {prompt}; moved {moved:?}");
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
pub(super) async fn guard_prompt_window(
    id: DisplayId,
    target: WindowTarget,
    cx: &mut AsyncApp,
) -> Result<(), ControlError> {
    let Some(prompt) = off(cx, move || {
        let prompt = crate::mac::alerts::prompt_window(target)?;
        let moved = crate::mac::alerts::send_home(&[id]);
        tracing::info!("refused an agent's action on the system prompt {prompt}; moved {moved:?}");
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

pub(super) fn foreign_point_error(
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
            .or_else(|| {
                c.displays
                    .get(owner_display)
                    .map(agent_screen_model::model::Display::label)
            })
    });
    ControlError::failed(held::foreign_top_window_message(
        id,
        owner_display,
        holder_label.as_deref(),
    ))
}

/// The generation of live display `id`, to check with `still_acting` after
/// an await.
pub(super) fn live_generation(
    core: &Entity<Core>,
    id: DisplayId,
    cx: &mut AsyncApp,
) -> Option<u64> {
    core.read_with(cx, |c, _| c.displays.live_generation(id))
}

/// Ensure display `id` is still the live display `generation` named and
/// the user has not taken it over. Distinguishes active Takeover on the
/// same generation (`takeover`) from teardown or Spare reclaim (`not_found`).
pub(super) fn ensure_still_acting(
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
pub(super) async fn title_bar_for(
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
pub(super) async fn drag_to(grab: Grab, to: (f64, f64), cx: &mut AsyncApp) -> bool {
    cx.background_executor()
        .spawn(async move { grab.drag_to(to) })
        .await
}

thread_local! {
    /// A drag an agent holds on a display across calls, from `left_mouse_down`
    /// to `left_mouse_up`, in a web page through the app's DevTools pipe.
    static HOLDS: std::cell::RefCell<std::collections::HashMap<DisplayId, devtools::Drag>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

/// The user took the display over: any title-bar grab ends, and an agent's
/// drag held through a pipe lets go where it is, as a posted one does.
pub(super) fn forget_grab(id: DisplayId) {
    GRAB.with(|g| g.borrow_mut().remove(&id));
}

pub(crate) fn release_hold(id: DisplayId) {
    forget_grab(id);
    if let Some(drag) = HOLDS.with(|h| h.borrow_mut().remove(&id)) {
        std::thread::spawn(move || drag.cancel());
    }
}

/// The user gave window `window` from display `id` to another session: a
/// drag the agent holds in it lets go, and a title-bar grab of it ends.
pub(super) fn release_hold_on(id: DisplayId, window: u32) {
    let in_window = HOLDS.with(|h| {
        h.borrow()
            .get(&id)
            .is_some_and(|drag| drag.window() == window)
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

thread_local! {
    static GRAB: std::cell::RefCell<std::collections::HashMap<DisplayId, Grab>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

pub(in crate::control) async fn target(
    core: &Entity<Core>,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<(DisplayId, (f64, f64)), ControlError> {
    let (id, point, _) = target_with_bounds(core, p, cx).await?;
    Ok((id, point))
}

async fn target_with_bounds(
    core: &Entity<Core>,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<(DisplayId, (f64, f64), Rect), ControlError> {
    let id = input_display(core, p, cx).await?;
    let (x, y) = super::wire::point_xy(p)?;
    let bounds = cg::display_bounds(id);
    Ok((id, global_in(core, id, x, y, bounds, cx)?, bounds))
}

/// Screenshot pixel → global point. Agents aim in the screenshot, which is
/// scaled down for displays over the image budget.
pub(super) fn global(
    core: &Entity<Core>,
    id: DisplayId,
    x: f64,
    y: f64,
    cx: &mut AsyncApp,
) -> Result<(f64, f64), ControlError> {
    global_in(core, id, x, y, cg::display_bounds(id), cx)
}

fn global_in(
    core: &Entity<Core>,
    id: DisplayId,
    x: f64,
    y: f64,
    bounds: Rect,
    cx: &mut AsyncApp,
) -> Result<(f64, f64), ControlError> {
    let size = display_size(core, id, cx);
    let scale = shot_scale(size);
    let (w, h) = ((size.0 * scale).round(), (size.1 * scale).round());
    // Half-open: x == w is the next display's first column.
    if !(0.0..w).contains(&x) || !(0.0..h).contains(&y) {
        return Err(ControlError::invalid(format!(
            "({}, {}) is outside the {}×{} screenshot",
            crate::num::round_i64(x),
            crate::num::round_i64(y),
            crate::num::round_i64(w),
            crate::num::round_i64(h)
        )));
    }
    Ok((bounds.x + x / scale, bounds.y + y / scale))
}

/// A display can move without changing its lifetime. A global point
/// computed before the release wait then names a different location.
pub(super) fn check_pointer_bounds(
    before: Rect,
    now: Rect,
    point: (f64, f64),
) -> Result<(), ControlError> {
    if before != now || !now.contains(point) {
        return Err(ControlError::failed(
            "the display bounds changed or the point left the display. Take a new screenshot before retrying",
        ));
    }
    Ok(())
}

#[test]
fn a_moved_display_invalidates_points_even_where_the_frames_overlap() {
    let before = Rect::new(1200., 100., 800., 600.);
    let point = (1400., 200.);
    assert!(check_pointer_bounds(before, before, point).is_ok());
    // The same display and lifetime moved while the release waited.
    let after = before.offset(100., 0.);
    assert!(after.contains(point));
    assert!(check_pointer_bounds(before, after, point).is_err());
    assert!(check_pointer_bounds(before, before.offset(-1000., 0.), point).is_err());
}

/// The strip at the top of the display holds the user's menu bar, left out
/// of screenshots: a click there would reach the user's front app. Main
/// thread.
pub(super) fn outside_menu_bar(id: DisplayId, (_, y): (f64, f64)) -> Result<(), ControlError> {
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
pub(super) fn show_pointer(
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

/// The user took over display `id` while the agent's input waited to go
/// out, so the rest of it never went (#287, ADR 0004). `some` when part of
/// it went out before.
pub(super) fn stopped_input(id: DisplayId, what: &str, some: bool) -> ControlError {
    let sent = if some {
        "after part of it went out"
    } else {
        "before it went out"
    };
    ControlError::takeover(format!(
        "the user took over display {id} {sent}, so the rest of {what} was not sent. Call wait_for_control to wait until they hand it back."
    ))
    .with_sent(some)
}

/// Whether the user is operating display `id`.
pub(super) fn takeover(core: &Entity<Core>, id: DisplayId, cx: &mut AsyncApp) -> bool {
    core.read_with(cx, |c, _| c.displays.get(id).is_some_and(|d| d.takeover))
}

pub(super) async fn move_pointer(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Arm, ControlError> {
    let (id, point, bounds) = target_with_bounds(core, p, cx).await?;
    let binding = display_binding(core, id, cx);
    if binding.kind == crate::model::DisplayKind::User {
        live_user_display_guard(core, &binding, cx)?;
        let modifiers = super::wire::modifiers(p)?;
        let target_pid = hit_user_display_at(point, cx).await?;
        let area = cg::display_bounds(id);
        let (x, y) = real_click::display_point(point, area);
        return Ok(Arm::Early(
            queued_direct_input(
                core,
                connection,
                &binding,
                p,
                format!("direct-move:{id}:{x}:{y}:{}", modifier_bits(modifiers)),
                format!("Move pointer to ({x}, {y}) on the user's screen"),
                target_pid,
                agent_screen_model::input_queue::DirectAction::Move {
                    at: point,
                    flags: crate::mac::input::flags(modifiers).0,
                },
                cx,
            )
            .await,
        ));
    }
    if let Some(grab) = GRAB.with(|g| g.borrow().get(&id).copied()) {
        show_pointer(core, id, point, false, cx);
        drag_to(grab, point, cx).await;
        return Ok(Arm::Early(reply(json!({}))));
    }
    if let Some(mut drag) = HOLDS.with(|h| h.borrow_mut().remove(&id)) {
        let generation = live_generation(core, id, cx);
        if forwarder_stopped(core, id, cx) {
            off(cx, move || drag.cancel()).await;
            return Err(ControlError::takeover(format!(
                "the user took over display {id}, which let go of the button where it was. Call wait_for_control to wait until they hand it back."
            )));
        }
        show_pointer(core, id, point, false, cx);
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
            core,
            id,
            generation,
            "during the move; the button was let go",
            cx,
        ) {
            off(cx, move || drag.cancel()).await;
            return Err(err);
        }
        HOLDS.with(|h| h.borrow_mut().insert(id, drag));
        return Ok(Arm::Early(reply(json!({}))));
    }
    let modifiers = super::wire::modifiers(p)?;
    background_move(core, id, point, bounds, modifiers, cx).await
}

async fn background_move(
    core: &Entity<Core>,
    id: DisplayId,
    point: (f64, f64),
    bounds: Rect,
    modifiers: crate::keychord::Modifiers,
    cx: &mut AsyncApp,
) -> Result<Arm, ControlError> {
    let generation = live_generation(core, id, cx);
    let forwarder = core.update(cx, |c, _| c.forwarder(id));
    let route = forwarder
        .prepare_agent_move(async |held| {
            check_pointer_bounds(bounds, cg::display_bounds(id), point)?;
            guard_agent_point(core, id, point, cx).await?;
            if held {
                return Ok(None);
            }
            let route = web_route(point, cx).await;
            guard_agent_point(core, id, point, cx).await?;
            Ok(Some(route))
        })
        .await
        .map_err(|error| mouse::prepare_error(core, error, cx))?;
    ensure_still_acting(core, id, generation, "before the pointer move", cx)?;
    check_pointer_bounds(bounds, cg::display_bounds(id), point)?;
    let note = match route {
        Some(Route::Pipe(page)) => {
            let bits = modifier_bits(modifiers);
            show_pointer(core, id, point, false, cx);
            off(cx, move || page.hover(point, bits))
                .await
                .map_err(|e| {
                    ControlError::failed(format!("the move didn't reach the page: {e}"))
                })?;
            return Ok(Arm::Finish(Ok(json!({ "route": "devtools" }))));
        }
        Some(Route::Unmapped(why)) => Some(format!(
            "Sent a background move only; could not map the web page under that point ({why}), so hover may follow the system pointer."
        )),
        Some(Route::Refused(_)) => Some(
            "Sent a background move only. Without a DevTools pipe, hover may follow the system pointer. Start a new instance with launch_app (for a browser, with arguments such as --user-data-dir=/tmp/profile, as a browser's default profile takes no pipe)."
                .to_string(),
        ),
        Some(Route::Posted) => Some(
            "Sent a background move only. AppKit tracking areas and tooltips may follow the system pointer."
                .to_string(),
        ),
        None => None,
    };
    show_pointer(core, id, point, false, cx);
    let sent = forwarder
        .move_to(point, modifiers)
        .await
        .map_err(|stopped| stopped_input(id, "the pointer move", stopped.sent))?;
    if let Some(busy) = app_busy(core, &forwarder, cx).await {
        return Err(busy);
    }
    let result = match (sent, note) {
        (false, _) => json!({ "note": "No window received a move event at that point." }),
        (true, Some(note)) => json!({ "route": "posted", "note": note }),
        (true, None) => json!({}),
    };
    Ok(Arm::Finish(Ok(result)))
}

pub(super) async fn cursor_position(
    core: &Entity<Core>,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let id = display(core, p, false, cx)?;
    let binding = display_binding(core, id, cx);
    if binding.kind == crate::model::DisplayKind::User {
        live_user_display_guard(core, &binding, cx)?;
        let bounds = cg::display_bounds(id);
        let scale = shot_scale((bounds.width, bounds.height));
        let pos = off(cx, crate::mac::real_input::cursor_location).await;
        live_user_display_guard(core, &binding, cx)?;
        return Ok(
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

/// Tell display `id`'s numbered elements what an action sent, and which
/// window its click hit. An error counts as sent unless it says nothing
/// went out.
pub(super) fn note_sent<T>(
    core: &Entity<Core>,
    id: DisplayId,
    ended: &Result<T, ControlError>,
    what: Option<Sent>,
    hit: Option<WindowId>,
    cx: &mut AsyncApp,
) {
    if let Some(what) = sent_by(ended, what) {
        core.update(cx, |c, _| c.note_sent(id, what, hit));
    }
}

/// Held while input that sends `what` goes out, until `note_sent`: nothing
/// acts on the view it may leave in between.
pub(super) fn going_out(
    core: &Entity<Core>,
    id: DisplayId,
    what: Option<Sent>,
    cx: &mut AsyncApp,
) -> Option<Delivery> {
    what.filter(|what| *what != Sent::Scroll)
        .map(|_| core.update(cx, |c, _| c.navigating(id)))
}

/// `what`, unless the action that `ended` sent nothing.
fn sent_by<T>(ended: &Result<T, ControlError>, what: Option<Sent>) -> Option<Sent> {
    what.filter(|_| went_out(ended))
}

fn went_out<T>(ended: &Result<T, ControlError>) -> bool {
    !matches!(ended, Err(e) if e.sent == Some(false))
}

#[test]
fn only_an_error_that_says_so_sent_nothing() {
    let failed = || ControlError::failed("why");
    assert!(went_out(&Ok(())));
    assert!(went_out::<()>(&Err(failed())));
    assert!(went_out::<()>(&Err(failed().with_sent(true))));
    assert!(!went_out::<()>(&Err(failed().before_input())));
}

pub(super) async fn scroll(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Arm, ControlError> {
    let (id, point) = target(core, p, cx).await?;
    let super::wire::ScrollParams { delta, modifiers } = super::wire::scroll_params(p)?;
    let binding = display_binding(core, id, cx);
    if binding.kind == crate::model::DisplayKind::User {
        live_user_display_guard(core, &binding, cx)?;
        let target_pid = hit_user_display_at(point, cx).await?;
        let area = cg::display_bounds(id);
        let (x, y) = real_click::display_point(point, area);
        return Ok(Arm::Early(
            queued_direct_input(
                core,
                connection,
                &binding,
                p,
                format!(
                    "direct-scroll:{id}:{x}:{y}:{}:{}:{}",
                    crate::num::round_i64(delta.0),
                    crate::num::round_i64(delta.1),
                    modifier_bits(modifiers)
                ),
                format!("Scroll at ({x}, {y}) on the user's screen"),
                target_pid,
                agent_screen_model::input_queue::DirectAction::Scroll {
                    at: point,
                    delta,
                    flags: crate::mac::input::flags(modifiers).0,
                },
                cx,
            )
            .await,
        ));
    }
    guard_agent_point(core, id, point, cx).await?;
    let forwarder = show_pointer(core, id, point, false, cx);
    let scrolled = forwarder
        .wheel(point, delta, modifiers)
        .await
        .map_err(|stopped| stopped_input(id, "the scroll", stopped.sent));
    let what = (!matches!(scrolled, Ok(false))).then_some(Sent::Scroll);
    note_sent(core, id, &scrolled, what, None, cx);
    scrolled?;
    if let Some(busy) = app_busy(core, &forwarder, cx).await {
        return Err(busy);
    }
    Ok(Arm::Finish(Ok(json!({}))))
}
