use super::{DEBUG_TICK_OFF, Shell};
use gpui::Context;
use std::time::{Duration, Instant};

/// What a grant opens on, read off the main thread: the user's event count,
/// their saved front, then the tap's live check last (`Shell::snapshot_holds`).
fn snapshot() -> (
    crate::mac::real_input::Saved,
    Option<crate::mac::real_input::ObserverToken>,
    u64,
) {
    use crate::mac::real_input;
    let seq = real_input::user_input_seq();
    (real_input::save(), real_input::observer_token(), seq)
}

impl Shell {
    /// In Auto or YOLO, open a grant for the requests that wait, once the
    /// mode's rule allows: in Auto when the hands are At Rest, in YOLO once
    /// no button or key is held and nothing hard stands in the way. No
    /// card and no Allow; an armed hold keeps the user's keys meanwhile
    /// (ADR 0025).
    pub(super) fn open_by_mode(&mut self, cx: &mut Context<Self>) {
        use crate::mac::{activity, armed_hold, real_input};
        use agent_screen_model::autonomy::{
            self, Blocker, Blockers, Busy, Crossing, Decision, ModeWait, OpenStep, Subject,
        };
        // A script checks that the mode's own re-look opens the grant,
        // with the tick out of the way (e2e instance only).
        if self.tick_driving && DEBUG_TICK_OFF.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        let mode = crate::autonomy::mode();
        let wanted = mode.acts() && self.core.read(cx).input_queue.mode_wanted();
        let now_ms = self.core.read(cx).elapsed_ms();
        let blockers = Blockers {
            looking: self.mode_opening,
            loan_running: self.loan_running,
            restoring: self.restoring,
            borrowing: crate::mac::ime::borrowing(),
            watching: real_input::watching(),
        };
        match autonomy::open_step(mode, wanted, blockers) {
            OpenStep::Idle => {
                self.mode_waiting = None;
                self.mode_retry.clear();
                self.set_mode_wait(None, cx);
                return;
            }
            OpenStep::Looking => return,
            // Not before the blocker's retry time, whichever drive comes.
            _ if self.mode_retry.wait_ms(now_ms) > 0 => {
                let wait = self.mode_retry.wait_ms(now_ms);
                self.relook_mode(wait, cx);
                return;
            }
            // Nothing else drives the queue when this clears: an observer
            // recovers on its own thread, a failed hold has no event.
            OpenStep::Blocked(blocker) => {
                self.mode_blocked(blocker, cx);
                return;
            }
            OpenStep::Look => {}
        }
        self.mode_waiting
            .get_or_insert_with(activity::Waiting::start);
        self.mode_opening = true;
        cx.spawn(async move |this, cx| {
            let hands = cx
                .background_executor()
                .spawn(async { activity::hands() })
                .await;
            let decision = autonomy::decide(mode, Crossing::RealInput, Subject::default(), &hands);
            let saved = match decision {
                Decision::Go => Some(cx.background_executor().spawn(async { snapshot() }).await),
                _ => None,
            };
            let _ = this.update(cx, |shell, cx| {
                shell.mode_opening = false;
                let sample_ms = agent_screen_model::user_activity::WAITING_SAMPLE_MS;
                let Some((saved, observed, seq)) = saved else {
                    let wait = match decision {
                        Decision::WaitHands(busy) => Some(ModeWait::Hands(busy)),
                        _ => None,
                    };
                    shell.set_mode_wait(wait, cx);
                    // Look again soon: the monitor samples faster meanwhile.
                    shell.relook_mode(sample_ms, cx);
                    return;
                };
                // The mode or the queue may have changed meanwhile.
                let still = crate::autonomy::mode() == mode && {
                    let input = &shell.core.read(cx).input_queue;
                    input.queue.grant().is_none()
                        && input.queue.pending_end().is_none()
                        && input.queue.active().is_none()
                        && input.mode_wanted()
                };
                // A Keyboard Borrow that started during those reads owns
                // the armed hold.
                if !still || shell.loan_running || shell.restoring || crate::mac::ime::borrowing() {
                    shell.drive_queue(cx);
                    return;
                }
                // In Auto the decision read the monitor's last sample: a
                // touch since, read now, with nothing awaited before the
                // observer arms, keeps the grant shut.
                if mode == agent_screen_model::autonomy::Mode::Auto
                    && activity::idle_ms_now() < hands.rest_ms()
                {
                    log::info!("autonomy: the user touched after the sample; no grant yet");
                    shell.set_mode_wait(Some(ModeWait::Hands(Busy::Active)), cx);
                    shell.relook_mode(sample_ms, cx);
                    return;
                }
                if !shell.snapshot_holds(observed, seq, cx) {
                    return;
                }
                // Armed hold first: without it no grant opens.
                if !armed_hold::start(mode) {
                    shell.mode_blocked(Blocker::ArmedHold, cx);
                    return;
                }
                real_input::arm(true);
                let opened = shell.core.update(cx, |core, cx| {
                    let opened = core.input_queue.open_by_mode(mode);
                    cx.notify();
                    opened
                });
                if !opened {
                    armed_hold::finish(None, true);
                    real_input::arm(false);
                    shell.relook_mode(sample_ms, cx);
                    return;
                }
                log::info!(
                    "autonomy: {} opened a grant (idle {} ms)",
                    mode.as_str(),
                    hands.idle_ms
                );
                shell.mode_waiting = None;
                shell.mode_retry.clear();
                shell.real_saved = Some(saved);
                shell.mode_opened = true;
                shell.glow.reset_lead();
                shell.drive_queue(cx);
                shell.sync_card(cx);
            });
        })
        .detach();
    }

    /// A blocker stopped the mode's attempt: report it, and try again once
    /// its retry time has passed.
    /// Whether a grant may open on the snapshot taken off the main thread:
    /// the live check's `observed` token and the user's event count `seq`
    /// when the front was saved. If not, wait or look again.
    fn snapshot_holds(
        &mut self,
        observed: Option<crate::mac::real_input::ObserverToken>,
        seq: u64,
        cx: &mut Context<Self>,
    ) -> bool {
        use crate::mac::real_input;
        use agent_screen_model::tap_health::{Snapshot, snapshot_holds};
        match snapshot_holds(
            observed.as_ref(),
            real_input::vouched_observer_token().as_ref(),
            seq,
            real_input::user_input_seq(),
        ) {
            Snapshot::Holds => true,
            // The observer may have gone during those reads, or its tap
            // was off in WindowServer: no glow, no real input.
            Snapshot::Unwatched => {
                self.mode_blocked(agent_screen_model::autonomy::Blocker::Observer, cx);
                false
            }
            // The saved front may no longer be the user's: save it again.
            Snapshot::Touched => {
                log::info!("autonomy: the user touched while the front was saved");
                self.relook_mode(agent_screen_model::user_activity::WAITING_SAMPLE_MS, cx);
                false
            }
        }
    }

    pub(super) fn mode_blocked(
        &mut self,
        blocker: agent_screen_model::autonomy::Blocker,
        cx: &mut Context<Self>,
    ) {
        let now_ms = self.core.read(cx).elapsed_ms();
        let wait = self.mode_retry.blocked(blocker, now_ms);
        self.set_mode_wait(
            Some(agent_screen_model::autonomy::ModeWait::Blocked(blocker)),
            cx,
        );
        self.relook_mode(wait, cx);
    }

    /// What the requests waiting for the mode wait on, for `input_queue
    /// status`. A blocker is logged as it starts and ends, not per look.
    fn set_mode_wait(
        &mut self,
        wait: Option<agent_screen_model::autonomy::ModeWait>,
        cx: &mut Context<Self>,
    ) {
        use agent_screen_model::autonomy::ModeWait;
        let was = self.core.read(cx).input_queue.waiting_on;
        if was == wait {
            return;
        }
        match (was, wait) {
            (_, Some(ModeWait::Blocked(blocker))) => {
                log::info!("autonomy: the grant waits: {}", blocker.waiting_on());
            }
            (Some(ModeWait::Blocked(blocker)), _) => {
                log::info!("autonomy: no longer {}", blocker.waiting_on());
            }
            _ => {}
        }
        self.core
            .update(cx, |core, _| core.input_queue.waiting_on = wait);
    }

    /// Drive the queue again after `ms`, so a mode's grant opens as soon as
    /// what blocked it clears. One look is scheduled at a time; it ends
    /// with no request waiting for the mode (`open_step` is `Idle`).
    fn relook_mode(&mut self, ms: u64, cx: &mut Context<Self>) {
        if self.mode_relook {
            return;
        }
        self.mode_relook = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(ms))
                .await;
            let _ = this.update(cx, |shell, cx| {
                shell.mode_relook = false;
                shell.drive_queue(cx);
            });
        })
        .detach();
    }

    /// In Auto or YOLO, start the front hold for the oldest front request
    /// by itself: in Auto when the hands are At Rest, in YOLO once a hold
    /// may start. Not for a Protected App, nor a display in Takeover
    /// (ADR 0025).
    pub(super) fn front_by_mode(&mut self, cx: &mut Context<Self>) {
        use agent_screen_model::autonomy::{self, Crossing, Decision, Subject};
        let mode = crate::autonomy::mode();
        if !mode.acts() || self.front_opening {
            return;
        }
        let first = {
            let core = self.core.read(cx);
            if core.input_queue.hold().is_some() || crate::mac::ime::borrowing() {
                return;
            }
            core.input_queue.first_front().filter(|(display, app)| {
                core.displays.get(*display).is_some_and(|d| !d.takeover)
                    && core.input_queue.may_start(*display, *app)
            })
        };
        let Some((display, app)) = first else {
            return;
        };
        // Only while the app is the user's front: otherwise the request
        // runs by itself.
        if crate::mac::input::front() != Some(app) {
            return;
        }
        self.front_opening = true;
        cx.spawn(async move |this, cx| {
            let (hands, protected) = cx
                .background_executor()
                .spawn(async move {
                    (
                        crate::mac::activity::hands(),
                        crate::autonomy::protected_pid(app),
                    )
                })
                .await;
            let subject = Subject {
                protected,
                ..Subject::default()
            };
            let decision = autonomy::decide(mode, Crossing::FrontHold, subject, &hands);
            let _ = this.update(cx, |shell, cx| {
                shell.front_opening = false;
                if decision != Decision::Go || crate::autonomy::mode() != mode {
                    return;
                }
                if shell.core.read(cx).input_queue.hold().is_some() {
                    return;
                }
                crate::control::front_hold::by_mode(shell.core.clone(), display, app, mode, cx);
            });
        })
        .detach();
    }

    /// A grant the mode opened ended: put the pointer, front app and
    /// focused window back, touched or not, then send what the armed hold
    /// kept, and let the next grant wait `HOLD_GAP_MS`.
    pub(super) fn end_mode_grant(
        &mut self,
        end: agent_screen_model::input_queue::GrantEnd,
        cx: &mut Context<Self>,
    ) {
        use crate::mac::{activity, armed_hold, real_input};
        let touched = real_input::touched();
        // A pop-up the grant was held for, still open as the front app
        // changes from its app to the user's and gone right after, teaches
        // that its app shows pop-ups only in front, unless the session's
        // own input may have closed it (`popup_hold::learned_from_hold`).
        let (popup, only_direct) = self.core.update(cx, |core, _| {
            (
                core.input_queue.take_held(),
                core.input_queue.take_ended_only_direct(),
            )
        });
        // Kept even when nothing is put back: the held keys go out only to
        // the saved front (#342).
        let saved = self.real_saved.take();
        // When a mode-opened grant ran only direct User Display input and the
        // user did not interrupt, atomically disarm the armed hold if zero
        // events were captured so no key can slip into `held` after we decide
        // to skip restoring focus. If any key is already held, keep the tap
        // armed and restore the saved front so held keys replay cleanly.
        let has_held_keys = if only_direct && !touched {
            !armed_hold::disarm_if_empty()
        } else {
            armed_hold::held() > 0
        };
        let close = agent_screen_model::autonomy::grant_close_for_grant(
            saved.and_then(|s| s.front),
            end.restore,
            only_direct,
            touched,
            has_held_keys,
        );
        self.mode_opened = false;
        self.glow.reset_lead();
        self.sync_bar(false, cx);
        self.restoring = true;
        self.sync_glow(cx);
        let started = Instant::now();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .spawn(async move {
                    use agent_screen_model::autonomy::GrantClose;
                    // Read before anything is put back.
                    let popup = popup.map(|held| {
                        crate::mac::popups::Held::at_end(held.pid, held.window, held.acted)
                    });
                    let confirmed = match (close, saved) {
                        (GrantClose::Restore, Some(saved)) => real_input::restore_by_mode(saved),
                        (GrantClose::Verify, Some(saved)) => real_input::still_front(saved),
                        _ => false,
                    };
                    // Only a confirmed restore to a known app teaches: a
                    // grant whose end only checked the front, or could not
                    // put it back, closed no pop-up that way
                    // (`popup_hold::learned_from_hold`).
                    if let Some(popup) = popup {
                        let restored_to = saved
                            .filter(|_| close == GrantClose::Restore && confirmed)
                            .and_then(|saved| saved.front);
                        popup.learn_after(restored_to);
                    }
                    if !confirmed && armed_hold::held() > 0 {
                        log::info!(
                            "autonomy: the saved front isn't in front; held keys are dropped"
                        );
                    }
                    armed_hold::finish(saved.map(|s| s.pointer), confirmed);
                    activity::hold_ended();
                    if !touched {
                        activity::completed_untouched();
                    }
                })
                .await;
            let _ = this.update(cx, |shell, cx| {
                log::info!(
                    "autonomy: the grant the mode opened ended{}",
                    if touched { " at the user's touch" } else { "" }
                );
                shell.glow.restored(Some(started.elapsed()));
                shell.restoring = false;
                shell.sync_glow(cx);
                real_input::arm(false);
                shell.core.update(cx, |core, cx| {
                    core.input_queue.ended(end);
                    cx.notify();
                });
                shell.drive_queue(cx);
            });
        })
        .detach();
    }

    /// What the menu's Autonomy items say now, for the menu and
    /// `debugAutonomy`.
    /// The front app saved at the open grant's start, put back as it ends:
    /// for `debugAutonomy`.
    pub fn saved_front(&self) -> Option<i32> {
        self.real_saved.and_then(|s| s.front)
    }
}
