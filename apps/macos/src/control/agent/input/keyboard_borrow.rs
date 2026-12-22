//! Keyboard Borrow through the user’s input method (ADR 0008).

use super::super::Params;
use super::keyboard::{app_turns, keys_allowed, keys_refused};
use super::{RunStop, stopped_input};
use crate::control::off;
use crate::control::server::ControlError;
use crate::control::ui_bridge::sync_glow;
use crate::core::Core;
use crate::keychord::KeyChord;
use crate::mac::{app, cg};
use crate::model::DisplayId;
use agent_screen_model::autonomy;
use gpui::{AsyncApp, Entity};
use serde_json::json;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Keys through the user's input method (ADR 0008). The display says the
/// agent has the user's keyboard while the keys go in, and the Red Glow and
/// the Input Bar show on the user's screens: without the glow, no key goes.
pub(in crate::control::agent) async fn through_input_method(
    core: &Entity<Core>,
    id: DisplayId,
    keys: Vec<KeyChord>,
    source: Option<String>,
    stop: Option<&RunStop>,
    cx: &mut AsyncApp,
) -> Result<Params, ControlError> {
    let forwarder = core
        .update(cx, |c, _| c.forwarder(id))
        .for_run(stop)
        .until_takeover();
    let bounds = cg::display_bounds(id);
    let _ = keys_allowed(core, id, &forwarder, bounds, cx).await?;
    let Some((target, host)) = forwarder.keys_focus(bounds).await else {
        if forwarder.agent_stopped() {
            forwarder.keys_done().await;
            return Err(stopped_input(id, "the keys", false));
        }
        // Busy first: every forwarder job, `keys_done` too, clears it.
        let error = keys_refused(core, &forwarder, id, cx).await;
        forwarder.keys_done().await;
        return Err(error);
    };
    let run = Borrowing {
        core,
        id,
        forwarder,
        bounds,
        target,
    };
    // The target first: a Protected App keeps Ask's rules, ADR 0008's 2 s
    // of quiet included, in every mode (ADR 0025).
    let bundle = off(cx, move || app::bundle_id(target.pid)).await;
    let protected = core.read_with(cx, |c, _| c.autonomy.protected(bundle.as_deref()));
    let mode = autonomy::for_target(crate::autonomy::mode(), protected);
    // In Auto the borrow waits up to `BORROW_WAIT_MS` for 2 s of quiet and
    // no composition, then runs (ADR 0025); in Ask it fails at once, as
    // ADR 0008 says.
    if borrow_wait(mode, cx).await
        && let Err(e) = run.after_wait(cx).await
    {
        run.forwarder.keys_done().await;
        return Err(e);
    }
    // The app's turn from here to the last key (ADR 0030), taken after
    // the wait for quiet hands so other sessions don't wait on it.
    let pids = [host.pid, target.pid];
    let turns = match app_turns(core, id, &run.forwarder, pids, "the keys", cx).await {
        Ok(turns) => turns,
        Err(stop) => {
            run.forwarder.keys_done().await;
            return Err(stop);
        }
    };
    let current = run.forwarder.keys_target(bounds).await;
    if current != Some(target) {
        if current.is_none() && !run.forwarder.agent_stopped() {
            let error = keys_refused(core, &run.forwarder, id, cx).await;
            run.forwarder.keys_done().await;
            return Err(error);
        }
        let was_stopped = run.forwarder.agent_stopped();
        run.forwarder.keys_done().await;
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
        run.forwarder.keys_done().await;
        return Err(ControlError::failed(why));
    }
    run.type_keys(turns, keys, source, mode, cx).await
}

struct Borrowing<'a> {
    core: &'a Entity<Core>,
    id: DisplayId,
    forwarder: crate::mac::input::Forwarder,
    bounds: crate::model::Rect,
    target: crate::model::WindowTarget,
}

impl Borrowing<'_> {
    async fn after_wait(&self, cx: &mut AsyncApp) -> Result<(), ControlError> {
        let (core, id, forwarder, bounds) = (self.core, self.id, &self.forwarder, self.bounds);
        let gone = core.read_with(cx, |c, _| {
            c.displays
                .get(id)
                .is_none_or(|d| d.takeover || !d.is_live())
        });
        if gone {
            return Err(ControlError::takeover(format!(
                "the user took over display {id} or it ended while the keys waited for their hands to rest. Call wait_for_control to wait until they hand it back."
            )));
        }
        let _ = keys_allowed(core, id, forwarder, bounds, cx).await?;
        let current = forwarder.keys_target(bounds).await;
        if current != Some(self.target) {
            if forwarder.agent_stopped() {
                return Err(stopped_input(id, "the keys", false));
            }
            if current.is_none() {
                return Err(keys_refused(core, forwarder, id, cx).await);
            }
            return Err(ControlError::failed(
                "the window that would take the keys changed while they waited for the user's hands to rest, so nothing was typed. Take a screenshot and try again",
            ));
        }
        Ok(())
    }

    fn give_back(&self, cx: &mut AsyncApp) {
        let id = self.id;
        self.core.update(cx, |c, cx| {
            if let Some(display) = c.displays.get_mut(id) {
                display.return_keyboard();
            }
            cx.notify();
        });
    }

    async fn type_keys(
        &self,
        turns: Vec<crate::mac::app_turn::Held>,
        keys: Vec<KeyChord>,
        source: Option<String>,
        mode: autonomy::Mode,
        cx: &mut AsyncApp,
    ) -> Result<Params, ControlError> {
        let (core, id, forwarder, target) = (self.core, self.id, &self.forwarder, self.target);
        let taken_over = || forwarder.once_sent().agent_stopped();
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
        if first {
            crate::mac::ime::clear_stop();
        }
        if !sync_glow(cx) {
            drop(borrow);
            self.give_back(cx);
            sync_glow(cx);
            if !taken_over() {
                forwarder.keys_done().await;
            }
            return Err(ControlError::failed(
                "Agent Screen couldn't show the red glow on the user's screens, which must show while their keyboard is borrowed, so nothing was typed",
            ));
        }
        let total = keys.len();
        if forwarder.agent_stopped() {
            drop(borrow);
            drop(turns);
            self.give_back(cx);
            sync_glow(cx);
            if !taken_over() {
                forwarder.keys_done().await;
            }
            return Err(stopped_input(id, "the keys", false));
        }
        let wake = waker(forwarder.clone(), target, move || {
            cg::window_bounds(target.window_id)
        });
        let cancel = cancel(forwarder);
        let typed = cx
            .background_executor()
            .spawn(async move {
                let typed = crate::mac::ime::type_keys(
                    target,
                    &keys,
                    source.as_deref(),
                    wake,
                    mode,
                    cancel,
                );
                drop(borrow);
                typed
            })
            .await;
        drop(turns);
        self.give_back(cx);
        sync_glow(cx);
        if !taken_over() {
            forwarder.keys_done().await;
        }
        // Keys that all went in count, also when the agent withdrew them.
        borrow_reply(typed, id, total, taken_over())
    }
}

/// What ends the borrow of `forwarder`'s keys: a Takeover since the call
/// came, also one handed back by now, or the end of the queued action they
/// are for (`Forwarder::for_run`).
fn cancel(forwarder: &crate::mac::input::Forwarder) -> crate::mac::ime::Cancel {
    let (run, display) = (forwarder.clone(), forwarder.once_sent());
    crate::mac::ime::Cancel {
        cancelled: Arc::new(move || run.agent_stopped()),
        taken_over: Arc::new(move || display.agent_stopped()),
    }
}

/// The wake click of a borrow, which `cancel`'s stop keeps from going out.
fn waker(
    forwarder: crate::mac::input::Forwarder,
    target: crate::model::WindowTarget,
    bounds: impl FnOnce() -> Option<crate::model::Rect>,
) -> impl FnOnce(Arc<dyn Fn() -> bool + Send + Sync>) {
    move |extra_stop| {
        if forwarder.agent_stopped() || extra_stop() {
            return;
        }
        if let Some(bounds) = bounds() {
            futures::executor::block_on(forwarder.wake_now_if(target, bounds, extra_stop));
        }
    }
}

fn borrow_reply(
    typed: Result<crate::mac::ime::BorrowOutcome, String>,
    id: DisplayId,
    total: usize,
    stopped: bool,
) -> Result<Params, ControlError> {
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
            ))
            .with_sent(true))
        }
        Ok(outcome) => match borrow_stopped(outcome, total) {
            None if stopped => {
                let suffix = if outcome.restored {
                    " and their app is in front again"
                } else {
                    ""
                };
                Err(ControlError::takeover(format!(
                    "the user took over display {id} as the {total} keys finished, so the input method stopped{suffix}. Call wait_for_control, then take a screenshot before continuing."
                ))
                .with_sent(true))
            }
            None => {
                let mut params = Params::new();
                if !outcome.restored {
                    params.insert(
                        "note".into(),
                        json!("all keys were sent, though the user's previous app couldn't be confirmed back in front"),
                    );
                }
                Ok(params)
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
pub(in crate::control::agent) fn borrow_stopped(
    outcome: crate::mac::ime::BorrowOutcome,
    total: usize,
) -> Option<String> {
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
            tracing::info!(
                "autonomy: a Keyboard Borrow waited {BORROW_WAIT_MS} ms for quiet: {decision:?}"
            );
            return true;
        }
        cx.background_executor()
            .timer(Duration::from_millis(WAITING_SAMPLE_MS))
            .await;
    }
}

#[cfg(test)]
mod tests;
