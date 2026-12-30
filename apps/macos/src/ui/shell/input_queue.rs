use super::{Shell, offset, rect};
use crate::loan::Report;
use crate::mac::native;
use crate::model::DisplayId;
use crate::ui::input_bar;
use agent_screen_model::glow::place::Cover;
use gpui::Context;
use objc2_foundation::NSRect;
use std::time::{Duration, Instant};

/// The Input Bar's distance from the bottom of the screen's visible area.
const BAR_MARGIN: f64 = 24.0;

/// No queue card is shorter: a bad measurement can't shrink it away.
pub(super) const MIN_QUEUE_HEIGHT: f32 = 200.0;

/// The tallest the queue card gets on a screen whose visible area is
/// `visible`: it stays clear of the Input Bar at the bottom.
pub(super) fn queue_max_height(visible: NSRect) -> f32 {
    let bar = f64::from(input_bar::size().1);
    crate::num::to_f32((visible.size.height - 6.0 - BAR_MARGIN - bar - 16.0).clamp(240.0, 640.0))
}

/// Lets go of the loan's input lock however the loan ends.
struct Unbind(crate::mac::armed_hold::LockId);

impl Drop for Unbind {
    fn drop(&mut self) {
        crate::mac::armed_hold::unbind_loan(self.0);
    }
}

impl Shell {
    /// Hand Over or Keep on display `id`'s waiting Window Request line.
    pub(crate) fn answer_window_wait(
        &mut self,
        id: DisplayId,
        expected_serial: Option<u64>,
        answer: crate::autonomy::WaitAnswer,
        cx: &mut Context<Self>,
    ) -> bool {
        self.core.update(cx, |core, cx| {
            core.answer_window_wait(id, expected_serial, answer, cx)
        })
    }

    /// "Let the agent continue" on the "Waiting for your mouse" line: opens a
    /// user grant ONLY for non-`each`, non-`ask_only` waiting requests (never
    /// approving an unrelated Protected App request on another display).
    pub(crate) fn allow_hands(&mut self, id: DisplayId, cx: &mut Context<Self>) {
        let previewed = self.core.update(cx, |core, cx| {
            let had = core.input_queue.hands_preview.remove(&id);
            cx.notify();
            had
        });
        if previewed {
            tracing::info!("display {id}: the hands line's preview was answered");
            return;
        }
        let approval = self.core.read(cx).input_queue.queue.approval();
        Self::approve_input(approval, Some(id), cx);
    }

    /// Show the Input Bar while a grant or a Keyboard Borrow lasts, at the
    /// bottom centre of the screen the card drops onto, or hide it. Showing
    /// it again redraws its clock.
    pub(super) fn sync_bar(&mut self, on: bool, cx: &mut Context<Self>) {
        // Keep the Stop chord (⌃⌥⌘.) registered during Ask-mode Input Grants
        // too, not only while Auto/YOLO is selected (ADR 0032).
        crate::mac::hotkey::set_grant_active(on);
        let Some((bar, window)) = self.bar.clone() else {
            return;
        };
        let on = on
            || input_bar::previewing()
            || crate::mac::ime::borrowing()
            || crate::mac::armed_hold::locked();
        if !on {
            if self.bar_shown {
                self.bar_shown = false;
                native::order_out(&window);
            }
            return;
        }
        bar.update(cx, |_, _, cx| cx.notify()).ok();
        if let Some((card, _)) = &self.card {
            card.update(cx, |_, _, cx| cx.notify()).ok();
        }
        if self.bar_shown {
            return;
        }
        let Some(frame) = self.bar_frame() else {
            return;
        };
        self.bar_shown = true;
        native::later(move || {
            native::set_alpha(&window, 0.0);
            native::set_frame(&window, offset(frame, -8.0));
            native::order_front(&window);
            native::animate(&window, frame, 1.0, 0.2);
        });
    }

    /// The bar painted at a new size: its window follows, still centred.
    /// An animation, as the one showing the bar may still run toward the
    /// size it had before, and would otherwise end there.
    pub(crate) fn fit_bar(&mut self, _cx: &mut Context<Self>) {
        if !self.bar_shown {
            return;
        }
        let (Some((_, window)), Some(frame)) = (&self.bar, self.bar_frame()) else {
            return;
        };
        let window = window.clone();
        native::later(move || {
            native::animate_frame(&window, frame, 0.12, native::Curve::Settle);
        });
    }

    /// Repaint the visible Input Bar (e.g., when held Stop-chord modifiers change).
    pub(super) fn repaint_bar(&self, cx: &mut Context<Self>) {
        if self.bar_shown
            && let Some((bar, _)) = &self.bar
        {
            bar.update(cx, |_, _, cx| cx.notify()).ok();
        }
    }

    fn bar_frame(&self) -> Option<NSRect> {
        let (_, visible) = self.host_screen()?;
        let (w, h) = input_bar::size();
        let (w, h) = (f64::from(w), f64::from(h));
        let x = visible.origin.x + (visible.size.width - w) / 2.0;
        Some(rect(
            x.round(),
            (visible.origin.y + BAR_MARGIN).round(),
            w,
            h,
        ))
    }

    pub(crate) fn answer_input(&mut self, approval: u64, allow: bool, cx: &mut Context<Self>) {
        if !allow {
            self.core.update(cx, |core, cx| {
                core.input_queue.decline(approval);
                cx.notify();
            });
            self.drive_queue(cx);
            return;
        }
        // Saved once, at grant start, to put back when it ends normally.
        // Off the UI thread: it asks WindowServer for the front app and
        // Accessibility for its windows, which can take seconds while that
        // app is busy (#287). A grant arms only after the user has been
        // idle a second, so waiting for it changes no order.
        Self::approve_input(approval, None, cx);
    }

    fn approve_input(approval: u64, hands: Option<DisplayId>, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                let saved = cx
                    .background_executor()
                    .spawn(async { crate::mac::real_input::save() })
                    .await;
                let retry = this
                    .update(cx, |shell, cx| {
                        if saved.is_none() && shell.real_saved.is_none() {
                            // A borrow or another pending approval owns the turn.
                            // Keep the original card serial through the wait.
                            return shell.core.read(cx).input_queue.queue.approval() == approval;
                        }
                        let granted = shell.core.update(cx, |core, cx| {
                            let granted = match hands {
                                Some(id) => core.input_queue.approve_hands(id, approval),
                                None => core.input_queue.approve(approval),
                            };
                            cx.notify();
                            granted
                        });
                        if granted {
                            shell
                                .grant_emergency_seq
                                .get_or_insert_with(crate::mac::armed_hold::emergency_seq);
                            if let Some(saved) = saved {
                                shell.real_saved.get_or_insert(saved);
                            }
                        }
                        shell.drive_queue(cx);
                        shell.sync_card(cx);
                        false
                    })
                    .unwrap_or(false);
                if !retry {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
            }
        })
        .detach();
    }

    pub(crate) fn revoke_input(&mut self, cx: &mut Context<Self>) {
        self.core.update(cx, |core, cx| {
            core.input_queue.revoke();
            cx.notify();
        });
        self.drive_queue(cx);
    }

    /// The user moved the mouse or pressed a key during a grant: the whole
    /// grant ends, and the pointer and front app stay where they are.
    pub(super) fn user_took_input(&mut self, cx: &mut Context<Self>) {
        if self.core.read(cx).input_queue.queue.grant().is_some() {
            if let Some(mode) = self.core.read(cx).input_queue.queue.mode_grant() {
                // The next grant waits for longer rest (ADR 0025).
                crate::mac::activity::interrupted();
                tracing::info!(
                    "autonomy: the user touched the pointer or keyboard; the grant {} opened ends",
                    mode.as_str()
                );
            }
            tracing::info!("input queue: the user took control back");
            self.revoke_input(cx);
        }
    }

    /// Run the Input Queue (ADR 0013): show the Red Glow during a grant,
    /// hand each loan to the executor, and clean up after the grant ends.
    /// Called on approval, revocation, a loan's end and once a second.
    pub(super) fn drive_queue(&mut self, cx: &mut Context<Self>) {
        use crate::mac::real_input;
        if self.loan_running || self.restoring {
            self.follow_displays(cx);
            return;
        }
        let (granted, ending) = self.core.update(cx, |core, _| {
            (
                core.input_queue.queue.grant().is_some(),
                core.input_queue.ending(),
            )
        });
        // By whether a hold was armed for the grant, not by who opened it
        // last: Allow makes a mode's grant the user's, and its hold must
        // still end.
        if let Some(end) = ending
            && end.armed
        {
            self.end_mode_grant(end, cx);
            return;
        }
        if let Some(end) = ending {
            self.end_user_grant(end, cx);
            return;
        }
        if !granted {
            self.grant_emergency_seq = None;
            self.sync_glow(cx);
            self.sync_bar(false, cx);
            // A disabled observer revoked the previous grant. Restore the
            // tap only after its loan and cleanup have both finished; the
            // waiting requests still need a fresh Allow.
            let queue = &self.core.read(cx).input_queue.queue;
            if queue.active().is_none() && queue.pending_end().is_none() {
                real_input::recover_observer();
                self.open_by_mode(cx);
            }
            return;
        }
        if self.abort_if_emergency_stopped(cx) {
            return;
        }
        self.mode_waiting = None;
        // No observer or glow, no real input.
        if !real_input::watching() {
            self.revoke_input(cx);
            return;
        }
        let shown = self.sync_glow_result(cx);
        if !shown.covered() {
            // No glow, no real input.
            if self.end_if_uncovered(shown, cx) {
                self.drive_queue(cx);
            }
            return;
        }
        self.sync_bar(true, cx);
        if real_input::touched() {
            self.user_took_input(cx);
            return;
        }
        // The user's hand may still be on the mouse that clicked Allow:
        // the first loan waits until they leave it alone for a moment, and
        // from then on their touch takes control back.
        if !real_input::armed() {
            if !self.core.read(cx).input_queue.queue.ready() {
                return;
            }
            let idle = crate::mac::ime::user_idle();
            if idle < 1.0 {
                // Look again the moment the hand has rested a second,
                // rather than at the next once-a-second tick.
                self.look_again_in(
                    Duration::from_secs_f64(1.0 - idle) + Duration::from_millis(10),
                    cx,
                );
                return;
            }
            let Some(saved) = &self.real_saved else {
                self.revoke_input(cx);
                return;
            };
            saved.arm();
        }
        if self.mode_opened
            && self.core.read(cx).input_queue.queue.mode_grant()
                == Some(agent_screen_model::autonomy::Mode::Auto)
        {
            let lead = Duration::from_millis(agent_screen_model::user_activity::LEAD_MS);
            if let Some(left) = self.glow.lead_remaining(lead) {
                self.look_again_in(left + Duration::from_millis(10), cx);
                return;
            }
        }
        self.start_next_loan(cx);
    }

    fn grant_emergency_stopped(&self) -> bool {
        self.grant_emergency_seq
            .is_some_and(|seq| crate::mac::armed_hold::emergency_seq() != seq)
    }

    pub(super) fn release_loan_lock(&mut self) {
        if let Some(id) = self.loan_lock_id.take() {
            crate::mac::armed_hold::unlock_id(id);
        }
    }

    fn abort_if_emergency_stopped(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.grant_emergency_stopped() {
            return false;
        }
        tracing::warn!(
            "input queue: emergency unlock fired before main-thread notification; stopping grant"
        );
        self.release_loan_lock();
        self.core.update(cx, |core, cx| {
            core.input_queue.stop();
            cx.notify();
        });
        self.drive_queue(cx);
        true
    }

    fn start_next_loan(&mut self, cx: &mut Context<Self>) {
        use crate::mac::real_input;
        if self.abort_if_emergency_stopped(cx) {
            return;
        }
        let grant_emg_seq = self
            .grant_emergency_seq
            .get_or_insert_with(crate::mac::armed_hold::emergency_seq);
        let grant_emg_seq = *grant_emg_seq;
        let loan = self.core.update(cx, |core, cx| {
            let loan = core.input_queue.start_loan();
            let display = loan
                .as_ref()
                .and_then(|(id, _)| core.input_queue.queue.request(*id).map(|r| r.owner.display));
            cx.notify();
            loan.zip(display)
        });
        let Some(((id, plan), display)) = loan else {
            if self.core.read(cx).input_queue.queue.popup_hold().is_none()
                && let Some(lock_id) = self.loan_lock_id.take()
            {
                crate::mac::armed_hold::unlock_id(lock_id);
                self.sync_glow(cx);
                self.sync_bar(true, cx);
            }
            return;
        };
        let mode_grant = self.core.read(cx).input_queue.queue.mode_grant();
        let is_auto =
            self.mode_opened && mode_grant == Some(agent_screen_model::autonomy::Mode::Auto);
        let saved_ptr = self
            .real_saved
            .as_ref()
            .and_then(real_input::Saved::pointer);
        let lock_mode = match mode_grant {
            Some(mode) if self.mode_opened => mode,
            _ => agent_screen_model::autonomy::Mode::Ask,
        };
        let lock_id = match crate::mac::armed_hold::ensure_grant_lock(
            self.loan_lock_id,
            lock_mode,
            saved_ptr,
            grant_emg_seq,
        ) {
            Ok(lock_id) => {
                self.loan_lock_id = Some(lock_id);
                lock_id
            }
            Err(err) => {
                self.loan_lock_id = None;
                let why = err.reason();
                tracing::warn!(
                    "input queue: input lock refused for request {id} ({why}); failing closed"
                );
                self.core.update(cx, |core, cx| {
                    core.input_queue.finish_loan(id, Some(why.into()), false);
                    cx.notify();
                });
                if err == crate::mac::armed_hold::AcquireError::EmergencyStopped
                    || self.grant_emergency_stopped()
                {
                    self.core.update(cx, |core, cx| {
                        core.input_queue.stop();
                        cx.notify();
                    });
                    self.drive_queue(cx);
                } else {
                    if mode_grant.is_some() {
                        self.mode_blocked(agent_screen_model::autonomy::Blocker::ArmedHold, cx);
                    }
                    self.revoke_input(cx);
                }
                return;
            }
        };
        self.glow.loan_started();
        self.loan_running = true;
        let shown = self.sync_glow_result(cx);
        let off_target = shown.cover == Cover::Agents
            && self
                .core
                .read(cx)
                .displays
                .get(display)
                .is_none_or(|d| d.kind != crate::model::DisplayKind::Virtual);
        let cover = crate::mac::glow_place::pass()
            .filter(|_| shown.covered() && !off_target && !(is_auto && shown.fresh));
        let Some(cover) = cover else {
            self.loan_running = false;
            self.release_loan_lock();
            let why = if off_target {
                agent_screen_model::glow::place::NOT_ON_TARGET
            } else if !shown.covered() {
                "the Red Glow could not cover every user screen"
            } else {
                "the screens changed before the Red Glow warning finished"
            };
            self.core.update(cx, |core, cx| {
                core.input_queue.finish_loan(id, Some(why.into()), false);
                cx.notify();
            });
            self.drive_queue(cx);
            return;
        };
        self.sync_bar(true, cx);
        self.run_loan(id, plan, display, (lock_id, cover), cx);
        self.follow_displays(cx);
    }

    fn end_user_grant(
        &mut self,
        end: agent_screen_model::input_queue::GrantEnd,
        cx: &mut Context<Self>,
    ) {
        use crate::mac::real_input;
        let loan_lock_id = self.loan_lock_id.take();
        self.grant_emergency_seq = None;
        // Keep observing through restoration: a user touch during
        // cleanup must prevent restoring over their new action.
        // When an Ask grant ran only direct User Display input and the
        // user did not interrupt, keep focus where the agent acted
        // instead of snapping back (ADR 0032).
        let only_direct = self
            .core
            .update(cx, |core, _| core.input_queue.take_ended_only_direct());
        let touched = real_input::touched();
        let should_restore = agent_screen_model::autonomy::grant_close_for_grant(
            Some(0),
            end.restore && !touched,
            only_direct,
            touched,
            false,
        ) == agent_screen_model::autonomy::GrantClose::Restore;
        let saved = self.real_saved.take().filter(|_| should_restore);
        // Cleanup is over: the glow goes in the same turn.
        let cleaned = move |shell: &mut Self, cx: &mut Context<Self>| {
            shell.restoring = false;
            shell.sync_glow(cx);
            shell.core.update(cx, |core, cx| {
                core.input_queue.ended(end);
                cx.notify();
            });
            shell.drive_queue(cx);
        };
        let Some(saved) = saved else {
            if let Some(lock_id) = loan_lock_id {
                crate::mac::armed_hold::unlock_id(lock_id);
            } else if crate::mac::armed_hold::locked() && !crate::mac::ime::borrowing() {
                tracing::warn!("armed hold: still on at a user grant's end; letting go");
                crate::mac::armed_hold::unlock();
            }
            self.glow.restored(None);
            cleaned(self, cx);
            self.sync_bar(false, cx);
            return;
        };
        self.sync_bar(false, cx);
        self.restoring = true;
        // The grant is over; the glow stays until the pointer and front are back.
        self.sync_glow(cx);
        let started = Instant::now();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .spawn(async move {
                    real_input::restore(&saved);
                    if let Some(lock_id) = loan_lock_id {
                        crate::mac::armed_hold::unlock_id(lock_id);
                    } else if crate::mac::armed_hold::locked() && !crate::mac::ime::borrowing() {
                        crate::mac::armed_hold::unlock();
                    }
                })
                .await;
            this.update(cx, |shell, cx| {
                shell.glow.restored(Some(started.elapsed()));
                cleaned(shell, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Show the glow again for a running loan that waits for it to cover the
    /// screens after a display change (`glow_place::Pass::wait`).
    pub(super) fn follow_displays(&mut self, cx: &mut Context<Self>) {
        use crate::mac::glow_place;
        if !self.loan_running || !glow_place::outdated() {
            return;
        }
        self.sync_glow_result(cx);
        if glow_place::outdated() {
            self.look_again_in(glow_place::APPKIT_LAG + Duration::from_millis(20), cx);
        }
    }

    fn look_again_in(&mut self, wait: Duration, cx: &mut Context<Self>) {
        if self.quiet_check {
            return;
        }
        self.quiet_check = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            this.update(cx, |shell, cx| {
                shell.quiet_check = false;
                shell.drive_queue(cx);
            })
            .ok();
        })
        .detach();
    }

    fn run_loan(
        &mut self,
        id: u64,
        plan: agent_screen_model::input_queue::Plan,
        display: DisplayId,
        (lock_id, cover): (crate::mac::armed_hold::LockId, crate::mac::glow_place::Pass),
        cx: &mut Context<Self>,
    ) {
        use crate::mac::real_input::{self, Outcome};
        let ok = self.core.read(cx).input_queue.loan_ok.clone();
        if !crate::mac::armed_hold::bind_loan(lock_id, &ok) {
            self.loan_running = false;
            let emergency_stopped = self.grant_emergency_stopped();
            self.core.update(cx, |core, cx| {
                core.input_queue
                    .finish_loan(id, Some("the loan was cancelled".into()), false);
                if emergency_stopped {
                    core.input_queue.stop();
                }
                cx.notify();
            });
            self.drive_queue(cx);
            return;
        }
        let grant_ms = {
            let input = &self.core.read(cx).input_queue;
            input
                .queue
                .grant()
                .map(|g| input.now().saturating_sub(g.since_ms))
        };
        let display_id = display;
        tracing::info!(
            "input queue: running request {id} on display {display_id}, {} ms into the approval",
            grant_ms.unwrap_or_default()
        );
        // Detach the physical mouse from the cursor whenever input is hard-locked
        // (or in YOLO) so cursor movement never drifts during the loan.
        let detach = crate::mac::armed_hold::is_lock_active(lock_id)
            || self.core.read(cx).input_queue.queue.mode_grant()
                == Some(agent_screen_model::autonomy::Mode::Yolo);
        // A real click may open a pop-up its app shows only while in
        // front: the loan looks for it, and the grant is then held for the
        // agent's next action (ADR 0028).
        let clicks = match &plan {
            agent_screen_model::input_queue::Plan::Click(click) => Some(click.target.pid),
            _ => None,
        };
        // The user allowed this very request on its card (ADR 0032).
        let queue = &self.core.read(cx).input_queue.queue;
        let user_allowed = queue.request(id).is_some_and(|r| r.each && r.approved);
        let (stage, going) = self.core.update(cx, |core, _| {
            let going = core.navigating_loan(display, &plan);
            (core.loan_stage(display), going)
        });
        cx.spawn(async move |this, cx| {
            let (outcome, popup, watched, report) = cx
                .background_executor()
                .spawn(async move {
                    let _unbind = Unbind(lock_id);
                    let ok = &*ok;
                    let auth = crate::loan::LoanAuth { ok, lock_id, cover };
                    // The App Turn comes first (ADR 0030): the user's mouse
                    // is never detached while the loan waits for one.
                    let turns = match crate::loan::take_turns(display, &plan, auth) {
                        Ok(turns) => turns,
                        Err(outcome) => return (outcome, None, None, Report::default()),
                    };
                    let baseline = crate::loan::Baseline::read(stage.as_ref(), &plan);
                    let report = crate::loan::Reporting::default();
                    let run = || {
                        let before = clicks.map(|pid| (pid, crate::mac::popups::before()));
                        let outcome = crate::loan::execute(display, plan, auth, user_allowed, &report);
                        let ended = Instant::now();
                        drop(turns);
                        let popup = before
                            .filter(|_| matches!(outcome, Outcome::Done))
                            .and_then(|(pid, before)| {
                                crate::mac::popups::opened_by_click(display, pid, &before, ok)
                                    .map(|popup| (pid, popup, before))
                            });
                        (outcome, popup, Some(ended))
                    };
                    let (outcome, popup, ended) = crate::loan::run_gated(
                        auth,
                        detach,
                        || real_input::detach_mouse_if(|| auth.valid()),
                        run,
                    )
                    .unwrap_or_else(|why| (Outcome::Refused(why), None, None));
                    (outcome, popup, baseline.zip(ended), report.take())
                })
                .await;
            this.update(cx, |shell, cx| {
                shell.loan_running = false;
                // What the loan sent decides a pop-up hold it ran under
                // (`Queue::finish`): refused, nothing was pressed.
                let (failure, sent) = outcome.receipt();
                if failure.is_some() {
                    tracing::warn!("input queue: request {id} ended: {outcome:?}");
                } else {
                    tracing::info!("input queue: request {id} completed");
                }
                let watched = watched.filter(|_| sent);
                crate::control::agent::guard_after_real_input(&shell.core, id, watched, cx);
                let emergency_stopped = shell.grant_emergency_stopped();
                let held = shell.core.update(cx, |core, cx| {
                    if emergency_stopped && core.input_queue.queue.grant().is_some() {
                        core.input_queue.stop();
                    } else if real_input::touched() && core.input_queue.queue.grant().is_some() {
                        core.input_queue.revoke();
                    }
                    let held = (!emergency_stopped)
                        .then_some(popup)
                        .flatten()
                        .filter(|(pid, popup, _)| {
                            core.input_queue.popup_opened(id, *pid, *popup)
                        });
                    core.loan_reported(display, report, sent);
                    drop(going);
                    core.input_queue
                        .finish_loan(id, failure.map(ToString::to_string), sent);
                    cx.notify();
                    held
                });
                if let Some((pid, popup, before)) = held {
                    tracing::info!(
                        "input queue: request {id} opened pop-up {} of app {pid}; the grant is held for it",
                        popup.window
                    );
                    crate::mac::popups::hold_began(id, display, pid, before);
                    Self::watch_popup_hold(id, cx);
                }
                shell.drive_queue(cx);
            }).ok();
        })
        .detach();
    }

    /// While the pop-up of real click `request` holds the grant open, look
    /// whether it is still on screen: once it closed, the hold ends and
    /// the user's front app comes back (ADR 0028). After the session typed,
    /// a pop-up the app opened for the new text takes its place
    /// (`Queue::popup_gone`). Ends by itself when the hold is over another
    /// way.
    fn watch_popup_hold(request: u64, cx: &mut Context<Self>) {
        let every = Duration::from_millis(agent_screen_model::popup_hold::HELD_LOOK_MS);
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(every).await;
                let window = this
                    .update(cx, |shell, cx| {
                        shell
                            .core
                            .read(cx)
                            .input_queue
                            .queue
                            .popup_hold()
                            .filter(|hold| hold.request == request)
                            .map(|hold| hold.window)
                    })
                    .ok()
                    .flatten();
                let Some(window) = window else {
                    return;
                };
                if cx
                    .background_executor()
                    .spawn(async move { crate::mac::popups::open(window) })
                    .await
                {
                    continue;
                }
                let successor = cx
                    .background_executor()
                    .spawn(async move { crate::mac::popups::held_open(request, window) })
                    .await;
                let released = this
                    .update(cx, |shell, cx| {
                        let released = shell.core.update(cx, |core, cx| {
                            let released = core.input_queue.popup_gone(request, successor);
                            cx.notify();
                            released
                        });
                        if released {
                            tracing::info!("input queue: pop-up {window} closed; its hold ends");
                            shell.drive_queue(cx);
                        } else if let Some(next) = successor {
                            tracing::info!(
                                "input queue: pop-up {window} closed after typing; the hold follows pop-up {next}"
                            );
                        }
                        released
                    })
                    .unwrap_or(true);
                if released {
                    return;
                }
            }
        })
        .detach();
    }
}
