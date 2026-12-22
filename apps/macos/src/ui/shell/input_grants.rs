use super::{DEBUG_TICK_OFF, Shell};
use gpui::Context;
use std::time::{Duration, Instant};

impl Shell {
    /// In Auto or YOLO, open a grant for the requests that wait, once the
    /// mode's rule allows: in Auto when the hands are At Rest, in YOLO once
    /// no button or key is held and nothing hard stands in the way. No
    /// card and no Allow; an armed hold keeps the user's keys meanwhile
    /// (ADR 0025).
    pub(super) fn open_by_mode(&mut self, cx: &mut Context<Self>) {
        use crate::mac::{activity, real_input};
        use agent_screen_model::autonomy::{self, Blockers, Crossing, Decision, OpenStep, Subject};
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
                Decision::Go => {
                    cx.background_executor()
                        .spawn(async { real_input::save() })
                        .await
                }
                _ => None,
            };
            this.update(cx, |shell, cx| {
                shell.finish_open_by_mode(mode, decision, hands, saved, cx);
            })
            .ok();
        })
        .detach();
    }

    fn finish_open_by_mode(
        &mut self,
        mode: agent_screen_model::autonomy::Mode,
        decision: agent_screen_model::autonomy::Decision,
        hands: agent_screen_model::user_activity::Hands,
        saved: Option<crate::mac::real_input::Saved>,
        cx: &mut Context<Self>,
    ) {
        use crate::mac::{activity, armed_hold, real_input};
        use agent_screen_model::autonomy::{self, Blocker, Busy, Decision, ModeWait};
        self.mode_opening = false;
        let sample_ms = agent_screen_model::user_activity::WAITING_SAMPLE_MS;
        let Some(saved) = saved else {
            let wait = match decision {
                Decision::WaitHands(busy) => Some(ModeWait::Hands(busy)),
                _ => None,
            };
            self.set_mode_wait(wait, cx);
            // Look again soon: the monitor samples faster meanwhile.
            self.relook_mode(sample_ms, cx);
            return;
        };
        // The mode or the queue may have changed meanwhile.
        let still = crate::autonomy::mode() == mode && {
            let input = &self.core.read(cx).input_queue;
            input.queue.grant().is_none()
                && input.queue.pending_end().is_none()
                && input.queue.active().is_none()
                && input.mode_wanted()
        };
        // A Keyboard Borrow that started during those reads owns
        // the armed hold.
        if !still || self.loan_running || self.restoring || crate::mac::ime::borrowing() {
            self.drive_queue(cx);
            return;
        }
        // In Auto the decision read the monitor's last sample: a
        // touch since, read now, with nothing awaited before the
        // observer arms, keeps the grant shut.
        if mode == autonomy::Mode::Auto && activity::idle_ms_now() < hands.rest_ms() {
            tracing::info!("autonomy: the user touched after the sample; no grant yet");
            self.set_mode_wait(Some(ModeWait::Hands(Busy::Active)), cx);
            self.relook_mode(sample_ms, cx);
            return;
        }
        // The observer may have gone during those reads: no glow,
        // no real input.
        if !real_input::watching() {
            self.mode_blocked(Blocker::Observer, cx);
            return;
        }
        let Ok((lock_id, grant_emg_seq)) = prepare_mode_grant_lock(mode, saved.pointer()) else {
            self.mode_blocked(Blocker::ArmedHold, cx);
            return;
        };
        saved.arm();
        let opened = self.core.update(cx, |core, cx| {
            let opened = core.input_queue.open_by_mode(mode);
            cx.notify();
            opened
        });
        if !opened {
            if let Some(id) = lock_id {
                armed_hold::unlock_id(id);
            }
            self.relook_mode(sample_ms, cx);
            return;
        }
        tracing::info!(
            "autonomy: {} opened a grant (idle {} ms)",
            mode.as_str(),
            hands.idle_ms
        );
        self.mode_waiting = None;
        self.mode_retry.clear();
        self.real_saved = Some(saved);
        self.loan_lock_id = lock_id;
        self.grant_emergency_seq = Some(grant_emg_seq);
        self.mode_opened = true;
        self.glow.reset_lead();
        self.drive_queue(cx);
        self.sync_card(cx);
    }

    /// A blocker stopped the mode's attempt: report it, and try again once
    /// its retry time has passed.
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
                tracing::info!("autonomy: the grant waits: {}", blocker.waiting_on());
            }
            (Some(ModeWait::Blocked(blocker)), _) => {
                tracing::info!("autonomy: no longer {}", blocker.waiting_on());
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
            this.update(cx, |shell, cx| {
                shell.mode_relook = false;
                shell.drive_queue(cx);
            })
            .ok();
        })
        .detach();
    }

    /// In Auto or YOLO, start the front hold for the oldest front request
    /// a call waits for, by itself: in Auto when the hands are At Rest, in YOLO once a hold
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
        // runs without a hold.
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
            this.update(cx, |shell, cx| {
                shell.front_opening = false;
                if decision != Decision::Go || crate::autonomy::mode() != mode {
                    return;
                }
                if shell.core.read(cx).input_queue.hold().is_some() {
                    return;
                }
                crate::control::front_hold::by_mode(shell.core.clone(), display, app, mode, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Put the pointer, front app and focused window back after a mode-opened
    /// grant ends, release its input lock, and enforce `HOLD_GAP_MS`.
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
        let saved = self.real_saved.take();
        let lock_id = self.loan_lock_id.take();
        self.grant_emergency_seq = None;
        if only_direct && !touched {
            if let Some(id) = lock_id {
                armed_hold::unlock_id(id);
            } else {
                armed_hold::unlock();
            }
        }
        let close = agent_screen_model::autonomy::grant_close_for_grant(
            saved.as_ref().and_then(|s| s.front),
            end.restore,
            only_direct,
            touched,
            false,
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
                    let popup = popup.map(|held| {
                        crate::mac::popups::Held::at_end(held.pid, held.window, held.acted)
                    });
                    let confirmed = match (close, saved.as_ref()) {
                        (GrantClose::Restore, Some(saved)) => real_input::restore_by_mode(saved),
                        (GrantClose::Verify, Some(saved)) => real_input::still_front(saved),
                        _ => false,
                    };
                    if let Some(popup) = popup {
                        let restored_to = saved
                            .as_ref()
                            .filter(|_| close == GrantClose::Restore && confirmed)
                            .and_then(|saved| saved.front);
                        popup.learn_after(restored_to);
                    }
                    if let Some(id) = lock_id {
                        armed_hold::unlock_id(id);
                    } else {
                        armed_hold::unlock();
                    }
                    activity::hold_ended();
                    if !touched {
                        activity::completed_untouched();
                    }
                })
                .await;
            this.update(cx, |shell, cx| {
                tracing::info!(
                    "autonomy: the grant the mode opened ended{}",
                    if touched { " at the user's touch" } else { "" }
                );
                shell.glow.restored(Some(started.elapsed()));
                shell.restoring = false;
                shell.sync_glow(cx);
                shell.core.update(cx, |core, cx| {
                    core.input_queue.ended(end);
                    cx.notify();
                });
                shell.drive_queue(cx);
            })
            .ok();
        })
        .detach();
    }

    /// What the menu's Autonomy items say now, for the menu and
    /// `debugAutonomy`.
    /// The front app saved at the open grant's start, put back as it ends:
    /// for `debugAutonomy`.
    pub(crate) fn saved_front(&self) -> Option<i32> {
        self.real_saved.as_ref().and_then(|s| s.front)
    }
}

fn prepare_mode_grant_lock(
    mode: agent_screen_model::autonomy::Mode,
    saved_pointer: Option<(f64, f64)>,
) -> Result<(Option<crate::mac::armed_hold::LockId>, u64), ()> {
    let grant_emg_seq = crate::mac::armed_hold::emergency_seq();
    let lock_id = if agent_screen_model::input_lock::lock_at_grant_open(mode) {
        crate::mac::armed_hold::start_grant_for_seq(mode, saved_pointer, grant_emg_seq)
            .map(Some)
            .map_err(|_| ())?
    } else if crate::mac::armed_hold::prepare() {
        None
    } else {
        return Err(());
    };
    if crate::mac::armed_hold::emergency_seq() != grant_emg_seq {
        if let Some(id) = lock_id {
            crate::mac::armed_hold::unlock_id(id);
        }
        return Err(());
    }
    Ok((lock_id, grant_emg_seq))
}

pub(super) fn acquire_loan_lock(
    grant_emergency_seq: u64,
    existing: Option<crate::mac::armed_hold::LockId>,
    ensure_lock: impl FnOnce(
        Option<crate::mac::armed_hold::LockId>,
        u64,
    ) -> Result<
        crate::mac::armed_hold::LockId,
        crate::mac::armed_hold::AcquireError,
    >,
) -> Result<crate::mac::armed_hold::LockId, crate::mac::armed_hold::AcquireError> {
    ensure_lock(existing, grant_emergency_seq)
}

#[cfg(test)]
mod tests {
    use super::acquire_loan_lock;
    use crate::mac::armed_hold::{self, AcquireError, LockId};
    use agent_screen_model::autonomy::Mode;

    #[test]
    fn loan_lock_fails_closed_when_acquisition_fails() {
        let err = acquire_loan_lock(5, None, |_, _| Err(AcquireError::Unavailable)).unwrap_err();
        assert_eq!(err, AcquireError::Unavailable);
        assert!(err.reason().contains("input lock could not start"));

        let stale = LockId::for_test(1);
        assert_eq!(
            acquire_loan_lock(5, Some(stale), |_, _| Err(AcquireError::Unavailable)),
            Err(AcquireError::Unavailable)
        );

        let fresh = LockId::for_test(2);
        assert_eq!(
            acquire_loan_lock(5, Some(stale), |_, seq| {
                assert_eq!(seq, 5);
                Ok(fresh)
            }),
            Ok(fresh)
        );
    }

    #[test]
    fn stale_grant_never_reacquires_when_emergency_seq_advances_before_state_acquire() {
        let _g = armed_hold::TEST_LOCK.lock();
        let grant_seq = armed_hold::emergency_seq();
        let initial = armed_hold::test_start_lock(Mode::Auto);
        assert_eq!(
            acquire_loan_lock(grant_seq, Some(initial), |existing, seq| {
                armed_hold::test_ensure_lock_with(existing, seq, || {
                    panic!("active lock must be reused under STATE")
                })
            }),
            Ok(initial)
        );

        // Release normally so the next call has to acquire a fresh lock, then
        // simulate Stop advancing EMERGENCY_SEQ right before STATE acquisition!
        armed_hold::unlock_id(initial);
        assert!(!armed_hold::locked());
        let race_lock = armed_hold::test_start_lock(Mode::Yolo);
        let err = acquire_loan_lock(grant_seq, None, |existing, seq| {
            armed_hold::test_ensure_lock_with(existing, seq, || {
                assert!(armed_hold::test_emergency_unlock(race_lock));
            })
        })
        .unwrap_err();
        assert_eq!(err, AcquireError::EmergencyStopped);
        assert!(err.reason().contains("emergency unlock"));
        assert!(!armed_hold::locked());
    }
}
