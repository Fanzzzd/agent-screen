mod panels;
mod park;
pub(crate) mod transaction;

pub(crate) use transaction::{CompatWindowEntry, EndSeed};

use super::Core;
use crate::mac::windows::LeftWhen;
use crate::model::{DisplayId, WindowId, WindowTarget};
use crate::numbers::Sent;
use agent_screen_model::hosted_panel::{self, HostedPanel};
use agent_screen_model::request::{Answer, Effect, Kind, RequestId, Unanswered};
use gpui::{AsyncApp, Context, Entity, WeakEntity};
use panels::PanelReturn;
use rustc_hash::FxHashMap;

impl Core {
    /// The user's windows go home as the agent stops using display `id`
    /// (#161), one at a time, as `window_access` return sends them, each
    /// given back right before its move. With the Transit Display's setting
    /// on, they wait there instead (ADR 0031). Only a window still on the
    /// display moves: one that already left, as one its app put back on the
    /// user's screen, stays where the user has it. A window that can't
    /// leave stays a Handover there, for the dismissal to return. The
    /// display closes once none is left.
    pub(crate) fn defer_end_handover(&mut self, id: DisplayId, window: WindowId) {
        if let Some(d) = self.displays.get(id)
            && d.ended
                .is_some_and(agent_screen_model::model::EndReason::returns_handovers)
            && !self
                .attempted_end_handovers
                .contains(&(id, d.lifetime, window))
        {
            let lt = d.lifetime;
            self.deferred_end_handovers.insert((id, lt, window));
            self.defer_end_transaction_handover(id, lt, window);
        }
    }

    /// One-shot return for a specific Handover on ended display `id` ONLY if
    /// its end-of-display return was deferred by Window Turn and never yet
    /// attempted (#414).
    pub(crate) fn return_deferred_end_handover(
        &mut self,
        id: DisplayId,
        window: WindowId,
        cx: &mut Context<Self>,
    ) {
        let Some(lt) = self
            .displays
            .get(id)
            .filter(|d| d.is_ended())
            .map(|d| d.lifetime)
        else {
            return;
        };
        if !self.deferred_end_handovers.remove(&(id, lt, window)) {
            return;
        }
        if self.attempted_end_handovers.contains(&(id, lt, window)) {
            return;
        }
        if self.is_returning_handover(id, lt, window) {
            self.await_take_back(id, lt, window);
            self.return_handover_targets(id, lt, Vec::new(), Vec::new(), cx);
            return;
        }
        let Some(target) = self
            .displays
            .handovers_at_end(id)
            .into_iter()
            .find(|t| t.window_id == window)
        else {
            self.reconcile_ineligible_end_handover(id, lt, window);
            return;
        };
        self.begin_end_transaction_handover(id, lt, target);
        self.return_handover_targets(id, lt, vec![target], Vec::new(), cx);
    }

    /// One-shot return for Handovers whose end-of-display return was deferred
    /// only because a Window Turn was still due or in flight (#414). Checks
    /// `turn_leaving` before `handovers_at_end` so an in-flight transfer whose
    /// source record was temporarily removed is never pruned before rollback.
    pub(crate) fn return_deferred_end_handovers(&mut self, cx: &mut Context<Self>) {
        if self.deferred_end_handovers.is_empty() {
            return;
        }
        let pending: Vec<(DisplayId, u64, WindowId)> =
            self.deferred_end_handovers.iter().copied().collect();
        let mut ready: FxHashMap<(DisplayId, u64), Vec<WindowTarget>> = FxHashMap::default();
        for (id, lt, w) in pending {
            let still_ended = self
                .displays
                .get(id)
                .is_some_and(|d| d.lifetime == lt && d.is_ended());
            if !still_ended {
                self.deferred_end_handovers.remove(&(id, lt, w));
                self.reconcile_ineligible_end_handover(id, lt, w);
                continue;
            }
            if self.displays.turn_leaving(id).contains(&w) {
                continue;
            }
            self.deferred_end_handovers.remove(&(id, lt, w));
            if self.attempted_end_handovers.contains(&(id, lt, w)) {
                continue;
            }
            if self.is_returning_handover(id, lt, w) {
                self.await_take_back(id, lt, w);
                ready.entry((id, lt)).or_default();
                continue;
            }
            if let Some(target) = self
                .displays
                .handovers_at_end(id)
                .into_iter()
                .find(|t| t.window_id == w)
            {
                self.begin_end_transaction_handover(id, lt, target);
                ready.entry((id, lt)).or_default().push(target);
            } else {
                self.reconcile_ineligible_end_handover(id, lt, w);
            }
        }
        for ((id, lt), targets) in ready {
            self.return_handover_targets(id, lt, targets, Vec::new(), cx);
        }
    }

    pub(crate) fn return_handovers(
        &mut self,
        id: DisplayId,
        moving: &[u32],
        cx: &mut Context<Self>,
    ) {
        self.return_handovers_with(id, moving, Vec::new(), cx);
    }

    /// `return_handovers`, with the panels an earlier look `found`.
    fn return_handovers_with(
        &mut self,
        id: DisplayId,
        moving: &[u32],
        found: Vec<HostedPanel>,
        cx: &mut Context<Self>,
    ) {
        let Some(d) = self.displays.get(id) else {
            return;
        };
        let from_lifetime = d.lifetime;
        let returns = d
            .ended
            .is_some_and(agent_screen_model::model::EndReason::returns_handovers);
        if returns {
            // Defer every Window Turn window leaving or arriving on `id` now,
            // including one whose record was temporarily moved off `id` while
            // its transfer is in flight (`Displays::transfer`), so a rollback
            // onto ended `id` still knows its return was never attempted (#414).
            for &w in moving {
                if !self
                    .attempted_end_handovers
                    .contains(&(id, from_lifetime, w))
                {
                    self.deferred_end_handovers.insert((id, from_lifetime, w));
                    self.defer_end_transaction_handover(id, from_lifetime, w);
                }
            }
        }
        let all = self.displays.handovers_at_end(id);
        let mut targets = Vec::new();
        for target in all {
            if moving.contains(&target.window_id) {
                if !self
                    .attempted_end_handovers
                    .contains(&(id, from_lifetime, target.window_id))
                {
                    self.deferred_end_handovers
                        .insert((id, from_lifetime, target.window_id));
                    self.defer_end_transaction_handover(id, from_lifetime, target.window_id);
                }
            } else if self.is_returning_handover(id, from_lifetime, target.window_id) {
                self.concurrent_end_return_waits
                    .insert((id, from_lifetime, target.window_id));
            } else if !self
                .attempted_end_handovers
                .contains(&(id, from_lifetime, target.window_id))
            {
                self.deferred_end_handovers
                    .remove(&(id, from_lifetime, target.window_id));
                targets.push(target);
            }
        }
        let missing: Vec<WindowId> = self
            .end_transactions
            .get(id, from_lifetime)
            .map(|tx| {
                tx.returning_ids()
                    .into_iter()
                    .filter(|w| {
                        !moving.contains(w)
                            && !targets.iter().any(|t| t.window_id == *w)
                            && !self
                                .attempted_end_handovers
                                .contains(&(id, from_lifetime, *w))
                            && !self.is_returning_handover(id, from_lifetime, *w)
                    })
                    .collect()
            })
            .unwrap_or_default();
        for w in missing {
            self.reconcile_ineligible_end_handover(id, from_lifetime, w);
        }
        if moving.is_empty()
            && !targets.is_empty()
            && let Some(candidate) = self.parking_candidate(id, from_lifetime, &targets)
        {
            self.check_transit(id, from_lifetime, candidate, targets, cx);
        } else {
            self.return_handover_targets(id, from_lifetime, targets, found, cx);
        }
    }

    /// Return `targets`, and the Open and Save panels of their apps and of
    /// the apps whose windows the user is taking back already (#700). `found`
    /// holds the panels an earlier look saw.
    fn return_handover_targets(
        &mut self,
        id: DisplayId,
        from_lifetime: u64,
        targets: Vec<WindowTarget>,
        found: Vec<HostedPanel>,
        cx: &mut Context<Self>,
    ) {
        let taken_back = panels::taken_back_in(
            &self.end_transactions,
            (id, from_lifetime),
            &self.in_flight_returning_handovers(id, from_lifetime),
            &targets,
        );
        if targets.is_empty() && taken_back.is_empty() {
            return;
        }
        if !super::hooks::ui_ready() {
            self.fail_end_handovers(
                id,
                from_lifetime,
                &targets,
                "window return runner is unavailable",
            );
            return;
        }
        let from_label = self
            .displays
            .get(id)
            .map(agent_screen_model::model::Display::label)
            .unwrap_or_default();
        // The end waits for these until their panels are its to wait for.
        for host in &taken_back {
            self.begin_returning_handover(id, from_lifetime, host.window_id);
        }
        // After this update: sending a window home updates Core too.
        cx.spawn(async move |this, cx| {
            let Some(core) = this.upgrade() else {
                return;
            };
            let hosts = [targets.as_slice(), &taken_back].concat();
            let panels = panels::probe(id, &hosts, found, cx).await;
            // Before any window's return is confirmed, so the end stays
            // `returning` until its panels have gone too (#700).
            let Ok((targets, panels, wants_transit)) = this.update(cx, |core, _| {
                let (targets, panels) =
                    core.claim_hosted_panels(id, from_lifetime, &targets, panels);
                for host in &taken_back {
                    core.end_returning_handover(id, from_lifetime, host.window_id);
                }
                let wants = core.wants_transit(id, &targets, &panels);
                (targets, panels, wants)
            }) else {
                return;
            };
            let transit = if wants_transit {
                crate::transit::open(&core, cx).await
            } else {
                None
            };
            let ctx = ReturnCtx {
                id,
                lifetime: from_lifetime,
                transit,
                from_label,
                panels,
            };
            let unavailable = "window return runner is unavailable";
            let mut waiting: Vec<WindowTarget> = Vec::new();
            for (idx, target) in targets.iter().copied().enumerate() {
                let step = match ctx.panel(target) {
                    Some(panel) => panels::run_one_return(&this, &core, &ctx, panel, cx).await,
                    None => run_one_handover_return(&this, &core, &ctx, target, cx).await,
                };
                match step {
                    TargetStep::Done | TargetStep::Stayed => {}
                    TargetStep::HostMoves => waiting.push(target),
                    TargetStep::RunnerUnavailable => {
                        waiting.extend(&targets[idx..]);
                        this.update(cx, |core, _| {
                            core.fail_end_handovers(id, from_lifetime, &waiting, unavailable);
                        })
                        .ok();
                        waiting.clear();
                        break;
                    }
                }
            }
            if transit.is_some() {
                crate::transit::arrived(&core, cx);
            }
            // Last, so a slow Take Back holds up no other window.
            for (idx, panel) in waiting.iter().filter_map(|t| ctx.panel(*t)).enumerate() {
                panels::hosts_settled(&this, &ctx, panel, cx).await;
                let step = panels::run_one_return(&this, &core, &ctx, panel, cx).await;
                if step == TargetStep::RunnerUnavailable {
                    this.update(cx, |core, _| {
                        core.fail_end_handovers(id, from_lifetime, &waiting[idx..], unavailable);
                    })
                    .ok();
                    break;
                }
            }
            this.update(cx, |core, cx| {
                core.wake_if_end_transaction_settled(id, from_lifetime);
                core.sweep_ended(cx);
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn begin_returning_handover(
        &mut self,
        display: DisplayId,
        lifetime: u64,
        window: WindowId,
    ) {
        *self
            .returning_handovers
            .entry((display, lifetime, window))
            .or_insert(0) += 1;
        self.note_launch_window_taken_back(display, lifetime, window);
    }

    pub(crate) fn end_returning_handover(
        &mut self,
        display: DisplayId,
        lifetime: u64,
        window: WindowId,
    ) {
        let mut finished = false;
        if let Some(count) = self
            .returning_handovers
            .get_mut(&(display, lifetime, window))
        {
            if *count <= 1 {
                self.returning_handovers
                    .remove(&(display, lifetime, window));
                finished = true;
            } else {
                *count -= 1;
            }
        }
        if finished {
            self.resolve_concurrent_end_return(display, lifetime, window);
        }
    }

    pub(crate) fn is_returning_handover(
        &self,
        display: DisplayId,
        lifetime: u64,
        window: WindowId,
    ) -> bool {
        self.returning_handovers
            .contains_key(&(display, lifetime, window))
    }

    pub(crate) fn in_flight_returning_handovers(
        &self,
        display: DisplayId,
        lifetime: u64,
    ) -> Vec<WindowId> {
        let mut windows: Vec<WindowId> = self
            .returning_handovers
            .keys()
            .filter_map(|&(d, lt, w)| (d == display && lt == lifetime).then_some(w))
            .collect();
        windows.sort_unstable();
        windows
    }

    /// Claim the active Window Request / Auto-wait / Window Turn slot on `id`,
    /// atomically replacing any earlier card or Auto wait on that display so
    /// two actionable requests never coexist (#414).
    pub(crate) fn begin_window_request(&mut self, id: DisplayId) -> u64 {
        self.next_window_request_seq += 1;
        let seq = self.next_window_request_seq;
        self.window_request_seq.insert(id, seq);
        self.window_request_atomics
            .entry(id)
            .or_insert_with(|| std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)))
            .store(seq, std::sync::atomic::Ordering::Release);
        self.window_waits.remove(&id);
        self.displays.cancel_window_request(id);
        self.window_notes.remove(&id);
        seq
    }

    /// Atomic mirror of `window_request_seq[id]` for off-thread move-lane
    /// validation so a superseded request cannot perform native placement (#414).
    pub(crate) fn window_request_atomic(
        &mut self,
        id: DisplayId,
    ) -> std::sync::Arc<std::sync::atomic::AtomicU64> {
        let cur = self.window_request_seq.get(&id).copied().unwrap_or(0);
        self.window_request_atomics
            .entry(id)
            .or_insert_with(|| std::sync::Arc::new(std::sync::atomic::AtomicU64::new(cur)))
            .clone()
    }

    /// Whether `seq` is still the latest Window Request / Auto-wait owner on `id`.
    pub(crate) fn is_current_window_request(&self, id: DisplayId, seq: u64) -> bool {
        self.window_request_seq.get(&id) == Some(&seq)
    }

    /// Wait in Auto for window `window` to be no longer In Use, as a line
    /// on display `id`. When `expected_seq` is `Some`, fails with `None` if a
    /// newer Window Request or wait superseded `expected_seq`; otherwise claims
    /// a new sequence token (#414).
    pub(crate) fn wait_for_window(
        &mut self,
        id: DisplayId,
        window: agent_screen_model::request::NamedWindow,
        expected_seq: Option<u64>,
        cx: &mut Context<Self>,
    ) -> Option<(
        u64,
        u64,
        futures::channel::oneshot::Receiver<crate::autonomy::WaitAnswer>,
    )> {
        let seq = match expected_seq {
            Some(seq) if !self.is_current_window_request(id, seq) => return None,
            Some(seq) => seq,
            None => self.begin_window_request(id),
        };
        self.window_wait_serial += 1;
        let serial = self.window_wait_serial;
        let (wait, rx) = crate::autonomy::WindowWait::new(serial, window);
        self.window_waits.insert(id, wait);
        cx.notify();
        Some((seq, serial, rx))
    }

    /// The wait `serial` on display `id` ended.
    pub(crate) fn end_window_wait(&mut self, id: DisplayId, serial: u64, cx: &mut Context<Self>) {
        if self
            .window_waits
            .get(&id)
            .is_some_and(|w| w.serial == serial)
        {
            self.window_waits.remove(&id);
            cx.notify();
        }
    }

    /// Atomically remove wait `serial` on display `id` when Auto commits to
    /// moving the window (#414). Returns `true` only if that exact wait was
    /// still present and unanswered, so a `Keep`/`HandOver` answer or wait
    /// replacement that landed earlier is still observed by the caller.
    pub(crate) fn take_unanswered_window_wait(
        &mut self,
        id: DisplayId,
        serial: u64,
        cx: &mut Context<Self>,
    ) -> bool {
        if self
            .window_waits
            .get(&id)
            .is_none_or(|w| w.serial != serial)
        {
            return false;
        }
        let removed = self.window_waits.remove(&id);
        cx.notify();
        removed.is_some_and(|w| !w.answered())
    }

    /// The user answered display `id`'s waiting line. When `expected_serial` is
    /// `Some`, refuses a stale button click from a replaced wait (#414).
    /// Marks `Keep` synchronously so Auto cannot take the window during an
    /// in-flight activity read.
    pub(crate) fn answer_window_wait(
        &mut self,
        id: DisplayId,
        expected_serial: Option<u64>,
        answer: crate::autonomy::WaitAnswer,
        cx: &mut Context<Self>,
    ) -> bool {
        let mut kept_window = None;
        let answered = self.window_waits.get_mut(&id).is_some_and(|w| {
            if expected_serial.is_some_and(|s| w.serial != s) {
                return false;
            }
            let wid = w.window.target.window_id;
            let ok = w.answer(answer);
            if ok && answer == crate::autonomy::WaitAnswer::Keep {
                kept_window = Some(wid);
            }
            ok
        });
        if let Some(wid) = kept_window {
            self.autonomy.keep(wid);
        }
        cx.notify();
        answered
    }

    /// The user answers display `id`'s request of `kind`, from the card, a
    /// notification or the conversation. The model decides what ends; this
    /// applies what it needs from the platform.
    pub(crate) fn answer(
        &mut self,
        id: DisplayId,
        kind: Kind,
        request: Option<RequestId>,
        answer: Answer,
        cx: &mut Context<Self>,
    ) -> Result<(), Unanswered> {
        let what = match &answer {
            Answer::Continue => "continue",
            Answer::Reply(_) => "reply",
            Answer::Give => "give",
            Answer::Keep => "keep",
        };
        let kept_window = if kind == Kind::Window && matches!(answer, Answer::Keep) {
            self.displays
                .get(id)
                .and_then(|d| d.requests.get(Kind::Window))
                .filter(|r| request.is_none_or(|rid| r.id == rid))
                .and_then(|r| match &r.ask {
                    agent_screen_model::request::Ask::Window { window, held }
                        if held.is_none()
                            || held.as_ref().is_some_and(|h| {
                                h.place == agent_screen_model::held::Place::Review
                            }) =>
                    {
                        Some(window.target.window_id)
                    }
                    _ => None,
                })
        } else {
            None
        };
        let effects = self
            .displays
            .answer(id, kind, request, answer, std::time::Instant::now())?;
        if let Some(wid) = kept_window {
            // Mark Keep synchronously with acceptance so a concurrent Auto/YOLO
            // check or replacement cannot act before `ask_window` resumes (#414).
            self.autonomy.keep(wid);
        }
        tracing::info!(
            "display {id}: the user answered its {} request: {what}",
            kind.as_str()
        );
        self.apply(effects, cx);
        cx.notify();
        Ok(())
    }

    /// What a request or Takeover transition needs from the platform, once.
    pub(super) fn apply(&mut self, effects: Vec<Effect>, cx: &mut Context<Self>) {
        for effect in effects {
            match effect {
                Effect::Takeover { display, takeover } => {
                    let on = takeover.on;
                    self.input_queue.takeover(display, on);
                    if !on {
                        // The user may have gone anywhere in its windows.
                        // Said before the agent's input goes on.
                        self.note_sent(display, Sent::Navigate, None);
                    }
                    self.stop_agent_input(display, takeover);
                    if on {
                        self.note_launch_takeover(display);
                    }
                    // A window that left the display meanwhile for no
                    // display at all goes back (#319). The Shell moves
                    // windows; it may be the caller, so after this update.
                    if !on && super::hooks::ui_ready() {
                        cx.defer(move |cx| {
                            super::hooks::put_back_stranded(display, cx);
                        });
                    }
                }
                // The Shell moves windows; it may be the caller, so after
                // this update. Carry the display's request sequence so a
                // replacement request cancels a stale deferred Hand Over (#414).
                Effect::HandOver { display, target } => {
                    let req_seq = self.window_request_seq.get(&display).copied();
                    if super::hooks::ui_ready() {
                        cx.defer(move |cx| {
                            super::hooks::hand_over_with_seq(
                                target, None, display, false, req_seq, cx,
                            );
                        });
                    }
                }
            }
            cx.notify();
        }
    }
}

struct ReturnCtx {
    id: DisplayId,
    lifetime: u64,
    transit: Option<DisplayId>,
    from_label: String,
    /// The Open and Save panels that keep the returning apps from taking
    /// input (#700).
    panels: Vec<PanelReturn>,
}

impl ReturnCtx {
    fn panel(&self, target: WindowTarget) -> Option<&PanelReturn> {
        self.panels.iter().find(|p| p.panel.target == target)
    }

    /// The Transit Display for `target`, unless its app waits on a panel:
    /// out of sight there, the user couldn't answer it.
    fn transit_for(&self, target: WindowTarget) -> Option<DisplayId> {
        self.transit
            .filter(|_| !panels::waits_on_panel(target, &self.panels))
    }

    /// Why `target` stays when it can't leave the ended display.
    fn stayed(&self, target: WindowTarget) -> String {
        self.panel(target)
            .map_or_else(|| STAYED.into(), |p| hosted_panel::stayed(&p.panel.app))
    }
}

const STAYED: &str = "window did not leave the ended display and stays there for review";

#[derive(Clone, Copy, PartialEq, Eq)]
enum TargetStep {
    Done,
    /// The window is still on the ended display.
    Stayed,
    /// A panel whose host is still on its way.
    HostMoves,
    RunnerUnavailable,
}

async fn run_one_handover_return(
    this: &WeakEntity<Core>,
    core: &Entity<Core>,
    ctx: &ReturnCtx,
    target: WindowTarget,
    cx: &mut AsyncApp,
) -> TargetStep {
    use agent_screen_model::transit::{Dest, ReturnCause, dest};

    let (id, from_lifetime, window) = (ctx.id, ctx.lifetime, target.window_id);
    // Only one still a Handover: the user may have taken it back while an
    // earlier window moved, and a second give-back would race their move.
    let Ok(given) = this.update(cx, |core, _| {
        let same_display = core
            .displays
            .get(id)
            .is_some_and(|d| d.lifetime == from_lifetime);
        if same_display && core.displays.turn_leaving(id).contains(&window) {
            core.defer_end_handover(id, window);
            return None;
        }
        let eligible = core
            .displays
            .get(id)
            .is_some_and(|d| d.lifetime == from_lifetime && d.handovers().contains(&target));
        let given = eligible
            .then(|| core.displays.give_back(id, target))
            .flatten();
        if given.is_some() {
            core.attempted_end_handovers
                .insert((id, from_lifetime, window));
            core.begin_returning_handover(id, from_lifetime, window);
            core.begin_end_transaction_handover(id, from_lifetime, target);
        } else {
            core.reconcile_ineligible_end_handover(id, from_lifetime, window);
        }
        given
    }) else {
        return TargetStep::Done;
    };
    let Some(given) = given else {
        return TargetStep::Done;
    };
    let home = given.home();
    // Read again for each window: the user may turn the setting off while an
    // earlier one moves (rule 10).
    let enabled = core.read_with(cx, |c, _| c.displays.transit.enabled);
    if let Some(to) = ctx.transit_for(target)
        && dest(enabled, ReturnCause::SessionStopped, home.as_ref(), true) == Dest::Transit
    {
        match crate::transit::send(core, to, target, home, &ctx.from_label, cx).await {
            crate::transit::Sent::Waits => {
                this.update(cx, |core, _| {
                    core.end_returning_handover(id, from_lifetime, window);
                    core.confirm_end_handover_transit(id, from_lifetime, window, to);
                })
                .ok();
                tracing::info!(
                    "display {id}: window {window} waits on the Transit Display as the display ended"
                );
                return TargetStep::Done;
            }
            crate::transit::Sent::Home(back) => {
                let rollback = (*back).clone();
                let Some(task) = super::hooks::send_home(target, to, Some(*back), cx) else {
                    this.update(cx, |core, _| {
                        core.displays.give_back_failed_on(to, rollback);
                        core.end_returning_handover(id, from_lifetime, window);
                    })
                    .ok();
                    return TargetStep::RunnerUnavailable;
                };
                let moved = task.await;
                this.update(cx, |core, _| {
                    core.end_returning_handover(id, from_lifetime, window);
                    if moved {
                        core.confirm_end_handover_returned(id, from_lifetime, window);
                    } else {
                        core.fail_end_handover(
                            id,
                            from_lifetime,
                            window,
                            "window did not leave the Transit Display",
                        );
                    }
                })
                .ok();
                tracing::info!(
                    "display {id}: window {window} went home from the Transit Display as its setting went off: {moved}"
                );
                return TargetStep::Done;
            }
            crate::transit::Sent::Failed => {}
        }
    }
    let rollback = given.clone();
    let when = match ctx.panel(target) {
        Some(_) => LeftWhen::OnAnother,
        None => LeftWhen::OffDisplay,
    };
    let Some(task) = super::hooks::send_home_if_there(target, id, Some(given), when, cx) else {
        this.update(cx, |core, _| {
            core.displays.give_back_failed_on(id, rollback);
            core.end_returning_handover(id, from_lifetime, window);
        })
        .ok();
        return TargetStep::RunnerUnavailable;
    };
    let left = task.await;
    this.update(cx, |core, _| {
        core.end_returning_handover(id, from_lifetime, window);
        if left {
            core.confirm_end_handover_returned(id, from_lifetime, window);
        } else {
            core.fail_end_handover(id, from_lifetime, window, ctx.stayed(target));
        }
    })
    .ok();
    if left {
        tracing::info!("display {id}: window {window} went back to the user as the display ended");
        TargetStep::Done
    } else {
        tracing::warn!(
            "display {id}: window {window} didn't leave the ended display; it stays a Handover there"
        );
        TargetStep::Stayed
    }
}
