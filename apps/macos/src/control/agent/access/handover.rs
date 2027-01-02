//! Places a user’s window under a Window Authorization.

use super::super::displays::lifetime::{ended_during_lifetime_in, still_live_in};
use super::super::windows::place_lifecycle::{
    MoveAuth, ReopenCheck, guard_placed_with, hold_for_lifetime_with,
};
use super::super::windows::reopen::{begin_reopen_handover, forget_reopened};
use super::request::{HELD_ELSEWHERE, NOW_ON_SCREEN, same_lifetime_in, transit_in_use};
use crate::control::off;
use crate::control::server::ControlError;
use crate::core::Core;
use crate::mac::{app, windows};
use crate::model::DisplayId;
use agent_screen_model::access::{Authority, ChatAction, Instruction, Refusal};
use agent_screen_model::autonomy;
use gpui::{AsyncApp, Entity};
use objc2::MainThreadMarker;
use serde_json::{Map, Value, json};

/// Internal error code returned by `hand_over` when Accessibility reports
/// `MoveError::NoWindow` (`"no such window"`), such as for an unpaired
/// out-of-process hosted panel (#694). `place_window` strips this code before
/// returning any error to an agent.
pub(in crate::control::agent) const NO_SUCH_WINDOW: &str = "no_such_window";

/// Hand one of the user's windows over on their word or under the
/// session's Window Access: claimed with the check in one step, checked
/// again right before it moves, and given up if a revoke, a Takeover, a
/// Take Back or the display ending came in between.
#[expect(
    clippy::too_many_arguments,
    reason = "window handover threads display, session, window, and placement context"
)]
pub(in crate::control::agent) async fn hand_over(
    core: &Entity<Core>,
    id: DisplayId,
    initial: Option<crate::model::Lifetime>,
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
    let mode_check = if let Authority::Mode(_) = authority {
        let (check, now_physical_on) = recheck_mode(core, id, target, &app_name, cx).await?;
        physical_on = now_physical_on;
        Some(check)
    } else {
        None
    };
    let from_dock = home.as_ref().is_some_and(|h| h.minimized);
    let claim = Claim {
        id,
        initial,
        request_seq,
        app_name: &app_name,
        target,
        physical_on,
        authority: &authority,
        home,
        words: words.as_deref(),
    };
    let ticket = core.update(cx, |c, cx| claim.run(c, cx))?;
    let moving = Moving {
        core,
        id,
        initial,
        target,
        ticket: &ticket,
        request_seq,
        app_name: &app_name,
        mode_moved: mode_check.is_some() || matches!(authority, Authority::Grant { .. }),
    };
    // Block any older reopen return from moving this window while this Hand Over
    // is in flight (#413).
    let _handover_guard = begin_reopen_handover(target.window_id);
    let screen = MainThreadMarker::new().and_then(|mtm| app::screen_name(id, mtm));
    // The last word before the move, on the main thread, where revokes,
    // Takeovers and Take Backs happen.
    let confirmed = core.update(cx, |c, _| moving.confirm(c));
    // Read with the confirmation: a Take Back after it bumps the count,
    // and the move then stays home.
    let seen = windows::times_returned(target.window_id);
    let (forwarder, live_flag, seq_guard, serials) = match confirmed {
        Ok(confirmed) => confirmed,
        Err(err) => {
            core.update(cx, |_, cx| cx.notify());
            return Err(err);
        }
    };
    tracing::info!(
        "display {id}: window {} ({app_name}) handed over by {by}{}",
        target.window_id,
        words
            .as_deref()
            .map(|w| format!(" on the user's words {w:?}"))
            .unwrap_or_default()
    );
    let guard_auth = match &authority {
        Authority::Grant { bundle_id } => Some(MoveAuth::Grant(bundle_id.clone())),
        _ => mode_check.map(|(bundle, in_transit)| MoveAuth::UserWindow { bundle, in_transit }),
    };
    let move_auth = guard_auth.clone();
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
                    && move_auth
                        .as_ref()
                        .is_none_or(|auth| auth.allowed_now(target.window_id))
            },
        )
    })
    .await;
    let (docked, unheld) = moving
        .settle(placed, guard_auth.clone(), serials, seen, cx)
        .await?;
    let from_dock = from_dock || docked;
    let landed = core.update(cx, |c, cx| moving.commit(c, cx, &authority))?;
    if !landed {
        return Err(ControlError::failed(format!(
            "the user took the {app_name} window back while it moved; it stays theirs"
        )));
    }
    if let Some(e) = unheld {
        if core.read_with(cx, |c, _| c.displays.get(id).is_some_and(|d| d.takeover)) {
            return Err(ControlError::takeover(Refusal::Takeover.message(&app_name)));
        }
        return Err(ControlError::failed(format!(
            "could not move the {app_name} window: {e}"
        )));
    }
    guard_placed_with(core, target, id, guard_auth, request_seq, None, cx);
    Ok(handed_over_reply(by, target.window_id, &title, from_dock))
}

type Confirmed = (
    crate::mac::input::Forwarder,
    std::sync::Arc<std::sync::atomic::AtomicBool>,
    Option<(std::sync::Arc<std::sync::atomic::AtomicU64>, u64)>,
    (Option<u64>, Option<u64>),
);

struct Moving<'a> {
    core: &'a Entity<Core>,
    id: DisplayId,
    initial: Option<crate::model::Lifetime>,
    target: crate::model::WindowTarget,
    ticket: &'a crate::model::Ticket,
    request_seq: Option<u64>,
    app_name: &'a str,
    mode_moved: bool,
}

impl Moving<'_> {
    fn confirm(&self, c: &mut Core) -> Result<Confirmed, ControlError> {
        let (id, initial, target, ticket) = (self.id, self.initial, self.target, self.ticket);
        let (request_seq, app_name) = (self.request_seq, self.app_name);
        let Some(live_flag) = initial.and_then(|(_, lt)| c.live_flag(id, lt)) else {
            if same_lifetime_in(c, id, initial) {
                c.displays.abandon_hand_over(id, ticket);
            }
            return Err(ended_during_lifetime_in(c, id, initial));
        };
        if request_seq.is_some_and(|seq| !c.is_current_window_request(id, seq)) {
            c.displays.abandon_hand_over(id, ticket);
            return Err(super::withdrawn_error(app_name));
        }
        let seq_guard = request_seq.map(|seq| (c.window_request_atomic(id), seq));
        match c.displays.confirm_hand_over(id, target, ticket) {
            Ok(()) => {
                let serials = c.displays.get(id).map_or((None, None), |d| {
                    let window = target.window_id;
                    (d.record_serial(window), d.handing_over_serial(window))
                });
                Ok((c.forwarder(id), live_flag, seq_guard, serials))
            }
            Err(refusal) => {
                c.displays.abandon_hand_over(id, ticket);
                Err(match refusal {
                    Refusal::Takeover => ControlError::takeover(refusal.message(app_name)),
                    _ => ControlError::failed(refusal.message(app_name)),
                })
            }
        }
    }

    /// Watch the window as any placement's before its record is committed, and
    /// undo a move that ends on the user's screen. Whether it came from the
    /// Dock, and why it isn't held though it didn't go back to the user.
    async fn settle(
        &self,
        placed: Result<windows::Recovered, String>,
        auth: Option<MoveAuth>,
        (record_serial, handover_serial): (Option<u64>, Option<u64>),
        seen: u64,
        cx: &mut AsyncApp,
    ) -> Result<(bool, Option<String>), ControlError> {
        let recovered = match placed {
            Ok(recovered) => recovered,
            // `AXPosition` already landed the window on display `id` before a
            // subsequent `AXSize` was cancelled: go on to commit the Handover
            // record so ownership matches physical placement and the window is
            // never stranded without a return record (#414).
            Err(_) if self.landed(cx).await => windows::Recovered::default(),
            Err(e) => return Err(self.give_up(&e, cx)),
        };
        // A Take Back from here on puts it back there.
        self.core.update(cx, |c, _| {
            if let Some(frame) = recovered.docked {
                c.displays.note_docked(self.id, self.ticket, frame);
            }
            // From another Space: it goes back there with its frame.
            if let Some(space) = recovered.space {
                c.displays.note_space(self.id, self.ticket, space);
            }
        });
        let target = self.target;
        let held = hold_for_lifetime_with(
            self.core,
            target,
            self.id,
            self.initial,
            auth,
            self.request_seq,
            record_serial,
            handover_serial,
            ReopenCheck::None,
            |c| {
                c.displays
                    .confirm_hand_over(self.id, target, self.ticket)
                    .map_err(|refusal| refusal.message(self.app_name))
            },
            cx,
        )
        .await;
        let Err(e) = held else {
            return Ok((recovered.docked.is_some(), None));
        };
        let with_user = off(cx, move || {
            windows::write_frame_unless_returned(target.window_id, seen, || {
                let with_user = windows::confirmed_on_user_display(target);
                if with_user {
                    recovered.undo(target);
                }
                Ok(with_user)
            })
        })
        .await
        .unwrap_or(true);
        if with_user {
            return Err(self.give_up(&e, cx));
        }
        Ok((recovered.docked.is_some(), Some(e)))
    }

    fn commit(
        &self,
        c: &mut Core,
        cx: &mut gpui::Context<Core>,
        authority: &Authority,
    ) -> Result<bool, ControlError> {
        let (id, initial, target, ticket) = (self.id, self.initial, self.target, self.ticket);
        let same_lt = same_lifetime_in(c, id, initial);
        let same_live = initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt));
        if same_lt {
            let landed = c.displays.commit_hand_over(id, ticket, None);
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
    }

    async fn landed(&self, cx: &mut AsyncApp) -> bool {
        let (id, initial, target) = (self.id, self.initial, self.target);
        self.core
            .read_with(cx, |c, _| same_lifetime_in(c, id, initial))
            && off(cx, move || windows::physically_on_display(id, target)).await
    }

    /// Abandon the claim on a window that isn't on the display, and say why.
    fn give_up(&self, e: &str, cx: &mut AsyncApp) -> ControlError {
        let (id, initial, app_name) = (self.id, self.initial, self.app_name);
        let (ended_err, takeover, superseded) = self.core.update(cx, |c, cx| {
            let same_lt = same_lifetime_in(c, id, initial);
            let same_live = initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt));
            if same_lt {
                c.displays.abandon_hand_over(id, self.ticket);
                cx.notify();
            }
            (
                (!same_live).then(|| ended_during_lifetime_in(c, id, initial)),
                c.displays.get(id).is_some_and(|d| d.takeover),
                self.request_seq
                    .is_some_and(|s| !c.is_current_window_request(id, s)),
            )
        });
        if let Some(err) = ended_err {
            return err;
        }
        if takeover {
            return ControlError::takeover(Refusal::Takeover.message(app_name));
        }
        if superseded {
            return super::withdrawn_error(app_name);
        }
        if e == windows::NOW_ON_SCREEN {
            return ControlError::with_code(NOW_ON_SCREEN, e);
        }
        if self.mode_moved && (e == "the display ended" || e == "cancelled") {
            return ControlError::failed(format!(
                "the {app_name} window wasn't moved: the user changed the Autonomy Mode or started using it. Call place_window again to ask for it"
            ));
        }
        if crate::control::agent::windows::hosted_panel::is_no_such_window_error(e) {
            return ControlError::with_code(
                NO_SUCH_WINDOW,
                format!("could not move the {app_name} window: {e}"),
            );
        }
        ControlError::failed(format!("could not move the {app_name} window: {e}"))
    }
}

type ModeCheck = (Option<String>, bool);

async fn recheck_mode(
    core: &Entity<Core>,
    id: DisplayId,
    target: crate::model::WindowTarget,
    app_name: &str,
    cx: &mut AsyncApp,
) -> Result<(ModeCheck, Option<DisplayId>), ControlError> {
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
        tracing::info!(
            "display {id}: window {w} ({app_name}) not taken: the mode decided {again:?} at the move"
        );
        return Err(ControlError::failed(format!(
            "the {app_name} window wasn't moved: the user changed the Autonomy Mode or started using it. Call place_window again to ask for it"
        )));
    }
    Ok(((bundle, transit.is_some()), now_physical_on))
}

struct Claim<'a> {
    id: DisplayId,
    initial: Option<crate::model::Lifetime>,
    request_seq: Option<u64>,
    app_name: &'a str,
    target: crate::model::WindowTarget,
    physical_on: Option<DisplayId>,
    authority: &'a Authority,
    home: Option<crate::model::Home>,
    words: Option<&'a str>,
}

impl Claim<'_> {
    fn run(
        self,
        c: &mut Core,
        cx: &mut gpui::Context<Core>,
    ) -> Result<crate::model::Ticket, ControlError> {
        let Self {
            id,
            initial,
            request_seq,
            app_name,
            target,
            physical_on,
            authority,
            home,
            words,
        } = self;
        still_live_in(c, id, initial)?;
        if request_seq.is_some_and(|seq| !c.is_current_window_request(id, seq)) {
            return Err(super::withdrawn_error(app_name));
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
        authority
            .check_grant(
                target.window_id,
                crate::autonomy::window_subject,
                crate::autonomy::unrestricted(),
            )
            .map_err(|r| match r {
                // The grant covers the app, so a consent subject here is a
                // Protected App or a Kept Window that needs the user.
                Refusal::NotGranted => ControlError::failed(format!(
                    "the {app_name} window is protected or kept, so it needs the user's answer: call place_window again"
                )),
                r => ControlError::failed(r.message(app_name)),
            })?;
        let ticket = c
            .displays
            .hand_over(id, target, authority, home)
            .map_err(|r| ControlError::failed(r.message(app_name)))?;
        if let (Some(access), Some(text)) = (c.displays.access_mut(id), words) {
            access.last = Some(Instruction {
                action: ChatAction::Place,
                text: text.to_string(),
            });
        }
        cx.notify();
        Ok(ticket)
    }
}

fn handed_over_reply(by: &str, window_id: u32, title: &str, from_dock: bool) -> Map<String, Value> {
    Map::from_iter([
        ("handedOver".into(), Value::Bool(true)),
        ("by".into(), json!(by)),
        // The route, as `by`; and the mode it was decided in.
        ("authority".into(), json!(by)),
        (
            "autonomyMode".into(),
            json!(crate::autonomy::mode().as_str()),
        ),
        // Which of the app's windows came, and from where.
        ("windowId".into(), json!(window_id)),
        ("title".into(), json!(title)),
        ("fromDock".into(), json!(from_dock)),
    ])
}
