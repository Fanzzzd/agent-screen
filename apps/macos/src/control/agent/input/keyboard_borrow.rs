//! Keyboard Borrow through the user’s input method (ADR 0008).

use super::super::Params;
use super::keyboard::{app_busy, app_turn, keys_allowed, no_keyboard_target};
use super::stopped_input;
use crate::control::off;
use crate::control::server::ControlError;
use crate::core::Core;
use crate::keychord::KeyChord;
use crate::mac::{app, cg};
use crate::model::DisplayId;
use agent_screen_model::app_turn::What;
use agent_screen_model::autonomy;
use gpui::{AsyncApp, Entity};
use serde_json::json;
use std::time::{Duration, Instant};

/// Keys through the user's input method (ADR 0008). The display says the
/// agent has the user's keyboard while the keys go in, and the Red Glow and
/// the Input Bar show on the user's screens: without the glow, no key goes.
pub(in crate::control::agent) async fn through_input_method(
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
    let turn = match app_turn(core, id, target.pid, What::Keys, cx).await {
        Ok(turn) => turn,
        Err(busy) => {
            run.forwarder.keys_done().await;
            return Err(busy);
        }
    };
    if run.forwarder.keys_target(bounds).await != Some(target) {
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
    run.type_keys(turn, keys, source, mode, cx).await
}

/// One Keyboard Borrow on a display's target window.
struct Borrowing<'a> {
    core: &'a Entity<Core>,
    id: DisplayId,
    forwarder: crate::mac::input::Forwarder,
    bounds: crate::model::Rect,
    target: crate::model::WindowTarget,
}

impl Borrowing<'_> {
    /// The wait took seconds: the display, its access and the target
    /// again, so the keys don't go to a window taken back meanwhile.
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
        keys_allowed(core, id, forwarder, bounds, cx).await?;
        if forwarder.keys_target(bounds).await != Some(self.target) {
            if forwarder.agent_stopped() {
                return Err(stopped_input(id, "the keys", false));
            }
            let busy = app_busy(core, forwarder, cx).await;
            return Err(busy.unwrap_or_else(|| ControlError::failed(
                "the window that would take the keys changed while they waited for the user's hands to rest, so nothing was typed. Take a screenshot and try again",
            )));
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

    /// Types the keys under the Red Glow, then gives the keyboard back.
    async fn type_keys(
        &self,
        turn: impl Sized,
        keys: Vec<KeyChord>,
        source: Option<String>,
        mode: autonomy::Mode,
        cx: &mut AsyncApp,
    ) -> Result<Params, ControlError> {
        let (core, id, forwarder, target) = (self.core, self.id, &self.forwarder, self.target);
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
            self.give_back(cx);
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
        self.give_back(cx);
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
        borrow_reply(typed, id, total, forwarder.agent_stopped())
    }
}

/// What a finished Keyboard Borrow means for the agent.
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
            )))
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
                )))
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
    crate::control::ui_bridge::sync_glow(cx)
}
