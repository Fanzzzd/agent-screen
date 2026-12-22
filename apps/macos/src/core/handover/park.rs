use super::in_flight::{INTERRUPTED, owed};
use super::plan::{AfterLook, after_look};
use super::{Core, panels};
use crate::core::{DisplayHandle, hooks};
use crate::mac::{cg, claims, display, windows};
use crate::model::{DisplayId, TransitCandidate, WindowTarget};
use crate::transit::Opening;
use gpui::Context;

impl Core {
    pub(super) fn parking_candidate(
        &self,
        id: DisplayId,
        lifetime: u64,
        targets: &[WindowTarget],
    ) -> Option<TransitCandidate> {
        if self.transit_opening.is_some()
            || !self.displays.transit.enabled
            || !hooks::ui_ready()
            || !self.can_park(id, lifetime)
            || targets.len() > MAX_NESTED_LANES
        {
            return None;
        }
        self.displays.transit_candidate(id, targets)
    }

    fn can_park(&self, id: DisplayId, lifetime: u64) -> bool {
        let same = |&(d, lt, _): &(DisplayId, u64, u32)| d == id && lt == lifetime;
        self.tucked.contains(&id)
            && self.displays.get(id).is_some_and(|d| {
                d.lifetime == lifetime
                    && matches!(&d.handle, DisplayHandle::Virtual(h) if h.id == id)
            })
            && !self.input_queue.holds_geometry()
            && self.input_queue.queue.owner(id).is_none()
            && self.input_queue.hold().is_none_or(|h| h.display != id)
            && !self.returning_handovers.keys().any(same)
            && !self.deferred_end_handovers.iter().any(same)
            && !self.attempted_end_handovers.iter().any(same)
    }

    pub(super) fn check_transit(
        &mut self,
        id: DisplayId,
        lifetime: u64,
        candidate: TransitCandidate,
        targets: Vec<WindowTarget>,
        cx: &mut Context<Self>,
    ) {
        let Some(before) = claims::with_settled(id, &targets, std::convert::identity) else {
            return self.return_handover_targets(id, lifetime, targets, Vec::new(), cx);
        };
        let checking = Opening::Checking(id, lifetime);
        if !checking.reserve(&mut self.transit_opening) {
            return self.return_handover_targets(id, lifetime, targets, Vec::new(), cx);
        }
        let held = owed(
            checking,
            cx.weak_entity(),
            &cx.to_async(),
            Self::check_cut_off,
        );
        let ids = self.virtual_ids();
        cx.spawn(async move |this, cx| {
            let pids = panels::pids(&targets);
            let look = cx.background_executor().spawn(async move {
                let layout = cg::display_change_state();
                let physical = physical_windows(id, &ids);
                // An app waiting on a panel goes home, where the user
                // can answer it (#700).
                let panels = windows::hosted_panels_on(id, &pids);
                (layout, physical, panels)
            });
            let (layout, physical, panels) = held.through(look).await;
            this.update(cx, |core, cx| {
                if !checking.release(&mut core.transit_opening) {
                    core.fail_all_returning_end_handovers(
                        id,
                        lifetime,
                        "transit parking check was superseded before completion",
                    );
                    return;
                }
                cx.notify();
                if core
                    .displays
                    .get(id)
                    .is_none_or(|d| d.lifetime != lifetime || !d.is_ended())
                {
                    core.fail_all_returning_end_handovers(
                        id,
                        lifetime,
                        "display ended or was removed before transit check finished",
                    );
                    return;
                }
                let attempted = &core.attempted_end_handovers;
                match after_look(
                    &mut core.displays,
                    &mut core.end_transactions,
                    &mut core.panel_claims,
                    (id, lifetime),
                    &targets,
                    &panels,
                    |w| attempted.contains(&(id, lifetime, w)),
                ) {
                    AfterLook::Replan(moving) => {
                        return core.return_handovers_with(id, &moving, panels, cx);
                    }
                    AfterLook::PanelsOnly(claimed) => {
                        for target in &targets {
                            core.reconcile_ineligible_end_handover(id, lifetime, target.window_id);
                        }
                        return core.return_handover_targets(id, lifetime, claimed, panels, cx);
                    }
                    AfterLook::Unchanged => {}
                }
                let now = core.elapsed_ms();
                let waiting = panels::with_hosts(
                    &core.displays,
                    &core.end_transactions,
                    (id, lifetime),
                    panels.clone(),
                );
                if !targets.iter().any(|t| panels::waits_on_panel(*t, &waiting))
                    && !layout.reconfiguring
                    && core.can_park(id, lifetime)
                    && with_idle_windows(&targets, &mut || {
                        claims::with_settled(id, &targets, |after| {
                            before == after
                                && layout == cg::display_change_state()
                                && core.displays.park_in_transit(&candidate, &physical, now)
                        })
                        .unwrap_or(false)
                    })
                {
                    core.confirm_end_parked_in_transit(id, lifetime, &targets);
                    core.forget_display_windows(id);
                    crate::transit::clear_viewer_input();
                    crate::lifecycle::note("transit", id, "in place");
                    tracing::info!(
                        "transit: display {id} keeps {} returning windows in place",
                        targets.len()
                    );
                } else {
                    core.return_handover_targets(id, lifetime, targets, panels, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// The check was cut off: the next return may open the Transit Display,
    /// and the windows the check was for stay for review.
    fn check_cut_off(&mut self, checking: Opening, cx: &mut Context<Self>) {
        checking.release(&mut self.transit_opening);
        if let Opening::Checking(id, lifetime) = checking {
            tracing::warn!("transit: the check of display {id} was cut off");
            self.fail_all_returning_end_handovers(id, lifetime, INTERRUPTED);
        }
        cx.notify();
        self.sweep_ended(cx);
    }
}

fn physical_windows(id: DisplayId, ids: &[DisplayId]) -> Vec<WindowTarget> {
    if !display::is_tucked(id, ids)
        || cg::unit_twin(id).is_some()
        || cg::mirror_set(id) != cg::MirrorSet::NotMirrored
    {
        return Vec::new();
    }
    let online = windows::online_display_areas();
    if !online.iter().any(|&(d, _, agent)| d == id && agent) {
        return Vec::new();
    }
    windows::filter_on_display(
        id,
        &windows::all(),
        &online,
        &std::collections::BTreeMap::new(),
    )
    .into_iter()
    .map(|w| w.target)
    .collect()
}

const MAX_NESTED_LANES: usize = 32;

fn with_idle_windows(targets: &[WindowTarget], commit: &mut dyn FnMut() -> bool) -> bool {
    let Some((target, rest)) = targets.split_first() else {
        return commit();
    };
    let w = target.window_id;
    windows::try_in_window_lane(w, || {
        !windows::is_users(w) && with_idle_windows(rest, commit)
    })
    .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::handover::in_flight::Owed;
    use futures::channel::oneshot;
    use futures::executor::LocalPool;
    use futures::task::LocalSpawnExt as _;
    use std::cell::Cell;
    use std::rc::Rc;

    const CHECKING: Opening = Opening::Checking(7, 1);

    /// `transit_opening`, held by the check of display 7.
    fn check() -> (Rc<Cell<Option<Opening>>>, Owed<Opening>) {
        let slot = Rc::new(Cell::new(None));
        assert!(with(&slot, |slot| CHECKING.reserve(slot)));
        assert!(!with(&slot, |slot| Opening::Making.reserve(slot)));
        let held = slot.clone();
        let held = Owed::new(CHECKING, move |checking| {
            with(&held, |slot| checking.release(slot));
        });
        (slot, held)
    }

    fn with<R>(slot: &Cell<Option<Opening>>, f: impl FnOnce(&mut Option<Opening>) -> R) -> R {
        let mut opening = slot.get();
        let out = f(&mut opening);
        slot.set(opening);
        out
    }

    #[test]
    fn a_check_cut_off_lets_the_next_return_open_the_transit_display() {
        let (slot, held) = check();
        let (_stalled, look) = oneshot::channel::<()>();
        let mut pool = LocalPool::new();
        let probe = async move {
            held.through(look).await.ok();
        };
        pool.spawner().spawn_local(probe).unwrap();
        pool.run_until_stalled();
        assert!(slot.get() == Some(CHECKING));
        drop(pool);
        assert!(slot.get().is_none());
        assert!(with(&slot, |slot| Opening::Making.reserve(slot)));

        // A look that panics.
        let (slot, held) = check();
        let panics = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            futures::executor::block_on(held.through(async {
                std::panic::resume_unwind(Box::new(()));
            }));
        }));
        assert!(panics.is_err());
        assert!(with(&slot, |slot| Opening::Making.reserve(slot)));
    }

    #[test]
    fn a_check_frees_only_its_own_opening() {
        let (slot, held) = check();
        futures::executor::block_on(held.through(async {}));
        // Done, so the update after it frees it.
        assert!(slot.get() == Some(CHECKING));
        assert!(with(&slot, |slot| CHECKING.release(slot)));

        let (slot, held) = check();
        // The user closed the display meanwhile, and another return opens it.
        slot.set(Some(Opening::Making));
        drop(held);
        assert!(slot.get() == Some(Opening::Making));
        assert!(!with(&slot, |slot| CHECKING.release(slot)));
    }
}
