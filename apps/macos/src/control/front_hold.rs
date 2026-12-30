//! The front hold (ADR 0013): the user pressed "Let the agent continue"
//! beside a display's waiting line. The actions waiting in the Input Queue
//! for the user to leave their front app run now: Agent Screen becomes the
//! front process for the moment they need, each goes in through the
//! background route as the call that waits for it sees the app no longer in
//! front (`front_queue`), and each hands the app's focus back to the
//! user's window. Then the app gets the front back with that window key.
//! The keys the user types meanwhile are held at the tap and go to their
//! window after; a mouse press ends the hold, and the rest waits again.
//! When the app's focused window isn't the user's, as while its web
//! sign-in shows, the actions still run and Agent Screen keeps the front
//! (`front_hold::Back::Stay`, #356).
//! The Red Glow shows, Live, from before the front is taken until the hold
//! is over; without it the hold doesn't start.
//! The rules are in `agent_screen_model::front_hold`.

use super::off;
use crate::core::Core;
use crate::mac::key_hold;
use crate::model::{DisplayId, WindowTarget};
use agent_screen_model::autonomy::Mode;
use agent_screen_model::front_hold::{
    self, Back, End, GIVE_BACK_MS, Initiator, Keys, Next, Phase, SETTLE_MS, Start,
};
use gpui::{App, AsyncApp, Entity};
use std::time::{Duration, Instant};

/// How often the hold looks at the front and the waiting actions.
const TICK: Duration = Duration::from_millis(20);

/// The user pressed the button for display `display` in Agent Screen's
/// window number `window`, which is key.
pub(crate) fn press(core: Entity<Core>, display: DisplayId, window: u32, cx: &mut App) {
    cx.spawn(async move |cx: &mut AsyncApp| {
        let end = hold(&core, display, None, window, Initiator::User, cx).await;
        let display_id = display;
        tracing::info!("front hold for display {display_id}: {end:?}");
    })
    .detach();
}

/// The Autonomy Mode starts display `display`'s front hold by itself: in
/// Auto with the hands At Rest, in YOLO once the request is queued
/// (ADR 0025). Agent Screen takes the front with `native::front_anchor`,
/// verified against `expected_app` and re-checked for Protected App status.
pub(crate) fn by_mode(
    core: Entity<Core>,
    display: DisplayId,
    expected_app: i32,
    mode: Mode,
    cx: &mut App,
) {
    let Some(window) = crate::mac::native::front_anchor() else {
        return;
    };
    let display_id = display;
    tracing::info!(
        "autonomy: {} starts the front hold for display {display_id} (pid {expected_app})",
        mode.as_str()
    );
    cx.spawn(async move |cx: &mut AsyncApp| {
        let end = hold(
            &core,
            display,
            Some(expected_app),
            window,
            Initiator::Mode(mode),
            cx,
        )
        .await;
        crate::mac::native::front_anchor_away();
        if let Some(end) = end {
            crate::mac::activity::hold_ended();
            match end {
                End::UserActed(_) => crate::mac::activity::interrupted(),
                End::Ran => crate::mac::activity::completed_untouched(),
                _ => {}
            }
        }
        tracing::info!("front hold for display {display_id} by mode: {end:?}");
    })
    .detach();
}

fn keys_input(keys: Option<&key_hold::Hold>) -> Keys {
    match keys.map(key_hold::Hold::status) {
        None => Keys::Quiet,
        Some(key_hold::Status::Ended) => Keys::Ended,
        Some(key_hold::Status::Holding {
            asked: Some(agent_screen_model::key_hold::End::Pressed),
            ..
        }) => Keys::Pressed,
        // Full: the user typed that much.
        Some(
            key_hold::Status::Holding { asked: Some(_), .. }
            | key_hold::Status::Holding { typed: true, .. },
        ) => Keys::Typed,
        Some(key_hold::Status::Holding { .. }) => Keys::Quiet,
    }
}

async fn run_hold(
    core: &Entity<Core>,
    (display, app, own): (DisplayId, i32, i32),
    (started, initiator): (Instant, Initiator),
    keys: Option<&key_hold::Hold>,
    mut phase: Phase,
    cx: &mut AsyncApp,
) -> End {
    loop {
        let input = keys_input(keys);
        let own_front = crate::mac::input::server_front() == own;
        // Not while the display is in a Takeover: they wait for its end.
        let pending = core.read_with(cx, |c, _| {
            let live = c.displays.get(display).is_some_and(|d| !d.takeover);
            if live {
                c.input_queue.pending_on(display, app)
            } else {
                0
            }
        });
        let elapsed = crate::num::millis(started.elapsed());
        match front_hold::next(
            phase,
            elapsed,
            own_front,
            pending,
            input,
            initiator.yields(),
        ) {
            Next::Wait => {}
            Next::Run => {
                phase = Phase::Running;
                // Only now, with WindowServer's word: the waiting actions
                // start once Agent Screen counts as the front app.
                if crate::mac::input::front() != Some(own) {
                    crate::mac::input::note_activation(Some(own));
                }
            }
            Next::End(end) => return end,
        }
        cx.background_executor().timer(TICK).await;
    }
}

fn keys_for(
    user: Option<WindowTarget>,
    app: i32,
    own: i32,
) -> Result<Option<key_hold::Hold>, KeyHoldBusy> {
    let Some(user) = user else {
        tracing::info!(
            "front hold: pid {app} has no window of the user's focused; the actions run and Agent Screen keeps the front"
        );
        return Ok(None);
    };
    let Some(keys) = key_hold::start_with(user, Some(own)) else {
        tracing::info!("front hold: another key hold goes on; nothing runs");
        return Err(KeyHoldBusy);
    };
    Ok(Some(keys))
}

struct KeyHoldBusy;

async fn back_target(
    app: i32,
    own: i32,
    start: Start,
    initiator: Initiator,
    cx: &mut AsyncApp,
) -> Option<Back> {
    let by_mode = matches!(initiator, Initiator::Mode(_));
    // For mode-initiated holds, re-verify `app` and the live front process
    // before touching AX or taking front, so a newly foregrounded Protected
    // App can never be displaced.
    let (back, blocked_front) = off(cx, move || {
        if by_mode && let Some(front) = mode_front_blocked(start, app, own) {
            return (None, Some(front));
        }
        let focused = crate::mac::ax::focused_window_id(app);
        let agents = focused.is_some_and(crate::mac::input::on_agent_display);
        (front_hold::back(focused, agents, initiator), None)
    })
    .await;
    if let Some(front) = blocked_front {
        tracing::info!(
            "front hold: pid {app} became protected or front changed to {front}; mode hold aborted"
        );
        return None;
    }
    if back.is_none() {
        tracing::info!("front hold: pid {app} has no window of the user's focused; nothing runs");
    }
    back
}

/// Run display `display`'s waiting actions, holding the front if their app
/// has it. None when nothing waits, or a hold goes on already. An action
/// no call waits for any more doesn't count (`InputQueue::waits_on`), so
/// the front is never taken for one that can't run.
pub(crate) async fn hold(
    core: &Entity<Core>,
    display: DisplayId,
    expected_app: Option<i32>,
    window: u32,
    initiator: Initiator,
    cx: &mut AsyncApp,
) -> Option<End> {
    let own = crate::num::own_pid();
    let app = core.read_with(cx, |c, _| c.input_queue.waits_on(display))?;
    if expected_app.is_some_and(|want| want != app) {
        let display_id = display;
        tracing::info!(
            "front hold: display {display_id} now waits on pid {app}, not approved pid {expected_app:?}; nothing runs"
        );
        return None;
    }
    let by_mode = matches!(initiator, Initiator::Mode(_));
    let start = front_hold::start(crate::mac::input::front(), own, app);
    if start == Start::NotNeeded {
        tracing::info!("front hold: pid {app} isn't in front; its actions run by themselves");
        return None;
    }
    let back = back_target(app, own, start, initiator, cx).await?;
    let user = match back {
        Back::User(window_id) => Some(WindowTarget {
            pid: app,
            window_id,
        }),
        Back::Stay => None,
    };
    if !crate::mac::native::user_screen_can_glow() {
        tracing::info!("front hold: no screen of the user's can show the red glow; nothing runs");
        return None;
    }
    let Ok(keys) = keys_for(user, app, own) else {
        return None;
    };
    // Read again: the call that waited may have left meanwhile.
    if !core.update(cx, |c, _| {
        c.input_queue.waits_on(display) == Some(app) && c.input_queue.start_hold(display, app)
    }) {
        drop(keys);
        return None;
    }
    // However the hold ends, even by a panic, its record goes, and the
    // glow with it.
    let _clear = Clear(core.clone(), cx.clone());
    // The glow first: the front isn't taken without it.
    if !super::ui_bridge::sync_glow(cx) {
        tracing::warn!("front hold: the red glow didn't show; nothing runs");
        core.update(cx, |c, _| c.input_queue.end_hold());
        drop(keys);
        return None;
    }
    if by_mode && let Some(front) = mode_front_blocked(start, app, own) {
        tracing::info!(
            "front hold: pid {app} became protected or front changed to {front} before taking front; mode hold aborted"
        );
        core.update(cx, |c, _| c.input_queue.end_hold());
        drop(keys);
        return None;
    }
    let started = Instant::now();
    let phase = Phase::Taking;
    if start == Start::Take {
        let taken = crate::mac::input::take_front(window);
        tracing::info!("front hold: Agent Screen asks for the front from pid {app}: {taken}");
    }
    let end = run_hold(
        core,
        (display, app, own),
        (started, initiator),
        keys.as_ref(),
        phase,
        cx,
    )
    .await;
    // Nothing more starts; what is sending finishes first.
    core.update(cx, |c, _| c.input_queue.end_hold());
    let ending = Instant::now();
    while core.read_with(cx, |c, _| c.input_queue.running_on(display, app)) > 0
        && ending.elapsed() < Duration::from_millis(SETTLE_MS)
    {
        cx.background_executor().timer(TICK).await;
    }
    let held_ms = started.elapsed().as_millis();
    let given = match user {
        Some(user) if front_hold::gives_back(end) => {
            Some(off(cx, move || give_back(app, user)).await)
        }
        _ => None,
    };
    tracing::info!(
        "front hold: {end:?} after {held_ms} ms; pid {app} back in front with the user's window key: {given:?}"
    );
    // The keys typed meanwhile go to the user's window now, and a press
    // after them.
    if let Some(keys) = keys {
        let id = keys.detach();
        if let Some(why) = front_hold::keys_end(end) {
            std::thread::spawn(move || key_hold::finish(id, why));
        }
    }
    Some(end)
}

/// Returns `Some(blocking_pid)` when a mode-initiated front hold must abort:
/// `app` became protected, the live WindowServer front process is no longer
/// what `start` expected (`app` for `Take`, `own` for `InFront`), or the
/// current front app (live or last activation) is a Protected App. Re-reads
/// `server_front()` AFTER all protection lookups so a Protected App gaining
/// focus during those lookups cannot be displaced by `take_front`.
fn mode_front_blocked(start: Start, app: i32, own: i32) -> Option<i32> {
    let expected = match start {
        Start::Take => app,
        Start::InFront => own,
        Start::NotNeeded => return Some(app),
    };
    if crate::autonomy::protected_pid(app) {
        return Some(app);
    }
    let current = crate::mac::input::server_front();
    if current != expected || (current > 0 && crate::autonomy::protected_pid(current)) {
        return Some(current);
    }
    if let Some(front) = crate::mac::input::front()
        && crate::autonomy::protected_pid(front)
    {
        return Some(front);
    }
    let final_front = crate::mac::input::server_front();
    if final_front != expected {
        return Some(final_front);
    }
    None
}

/// Clears the hold's record when the hold ends. After a panic the record
/// stays, and the next press replaces it once it is stale
/// (`front_hold::STALE_MS`): touching the app mid-panic could panic again.
struct Clear(Entity<Core>, AsyncApp);

impl Drop for Clear {
    fn drop(&mut self) {
        if std::thread::panicking() {
            return;
        }
        self.0.update(&mut self.1, |c, cx| {
            c.input_queue.clear_hold();
            cx.notify();
        });
        super::ui_bridge::sync_glow(&mut self.1);
    }
}

/// Give app `app` the front back, with the user's window `user` key, and
/// say whether both hold. Everything here counts against `GIVE_BACK_MS`,
/// from its first line: the front first, as `give_front` makes `user` key
/// with it, then, only if it didn't, an `AXMain` write on a thread of its
/// own, since that write can wait on the app and the input gate. A late
/// write lands on the user's own window.
fn give_back(app: i32, user: WindowTarget) -> bool {
    let asked = Instant::now();
    let limit = Duration::from_millis(GIVE_BACK_MS);
    let key = || crate::mac::ax::focused_window_id(app) == Some(user.window_id);
    let sent = crate::mac::input::give_front(app, user.window_id);
    let mut activated = false;
    let mut made_main = false;
    loop {
        let front = crate::mac::input::server_front() == app;
        // A focus read may take its 0.1 s timeout: none starts that late.
        let room = asked.elapsed() + Duration::from_millis(100) <= limit;
        if front && room && key() {
            crate::mac::input::note_activation(Some(app));
            return true;
        }
        if !room {
            if front {
                crate::mac::input::note_activation(Some(app));
            }
            return false;
        }
        if front && !made_main {
            // Each action's hand-back made the user's window the app's key
            // window; one may have been cut short.
            made_main = true;
            std::thread::spawn(move || crate::mac::ax::make_main(user));
        }
        // Some apps, Electron ones and Dia, stay behind: activate them.
        if !front && !activated && asked.elapsed() >= Duration::from_millis(200) {
            activated = true;
            tracing::warn!(
                "front hold: pid {app} didn't take the front back (asked: {sent}); activating it"
            );
            crate::mac::app::activate(app);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}
