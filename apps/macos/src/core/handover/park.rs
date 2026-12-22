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
        let reservation = Some(Opening::Checking(id, lifetime));
        self.transit_opening = reservation;
        let ids = self.virtual_ids();
        cx.spawn(async move |this, cx| {
            let pids = panels::pids(&targets);
            let (layout, physical, panels) = cx
                .background_executor()
                .spawn(async move {
                    let layout = cg::display_change_state();
                    let physical = physical_windows(id, &ids);
                    // An app waiting on a panel goes home, where the user
                    // can answer it (#700).
                    let panels = windows::hosted_panels_on(id, &pids);
                    (layout, physical, panels)
                })
                .await;
            this.update(cx, |core, cx| {
                if core.transit_opening != reservation {
                    core.fail_all_returning_end_handovers(
                        id,
                        lifetime,
                        "transit parking check was superseded before completion",
                    );
                    return;
                }
                core.transit_opening = None;
                cx.notify();
                let Some(d) = core
                    .displays
                    .get(id)
                    .filter(|d| d.lifetime == lifetime && d.is_ended())
                else {
                    core.fail_all_returning_end_handovers(
                        id,
                        lifetime,
                        "display ended or was removed before transit check finished",
                    );
                    return;
                };
                let here = targets
                    .iter()
                    .any(|t| d.records.get(&t.window_id).is_some_and(|r| r.target == *t));
                let moving = core.displays.turn_leaving(id);
                // The user may have taken a panel's host back meanwhile: the
                // panel is the end's to wait for before that host settles.
                let claimed = if here && moving.is_empty() {
                    Vec::new()
                } else {
                    core.claim_found_panels(id, lifetime, &targets, &panels)
                };
                if !moving.is_empty() {
                    return core.return_handovers_with(id, &moving, panels, cx);
                }
                if !here {
                    for target in &targets {
                        core.reconcile_ineligible_end_handover(id, lifetime, target.window_id);
                    }
                    return core.return_handover_targets(id, lifetime, claimed, panels, cx);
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
