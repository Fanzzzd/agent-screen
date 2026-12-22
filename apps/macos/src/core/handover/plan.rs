//! What the end of a display does with each Handover still on it, before
//! any of them moves.

use super::panels::{PanelClaims, claim_panels_in, with_hosts};
use crate::model::{DisplayId, Displays, EndReason, WindowId, WindowTarget};
use agent_screen_model::end_transaction::EndTransactions;
use agent_screen_model::hosted_panel::HostedPanel;

/// The Handovers of an ended display by what happens to each now.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct ReturnPlan {
    /// A Window Turn takes them, or is due to.
    pub(crate) deferred: Vec<WindowId>,
    /// The user is taking them back already.
    pub(crate) taken_back: Vec<WindowId>,
    pub(crate) targets: Vec<WindowTarget>,
    /// The end waits for them, but they are no longer the display's.
    pub(crate) missing: Vec<WindowId>,
}

/// `moving` are the windows a Window Turn takes off display `id`, `in_flight`
/// tells those a return moves now, and `attempted` those this end returned
/// or tried to.
pub(crate) fn plan_returns<H>(
    displays: &Displays<H>,
    end_transactions: &EndTransactions,
    (id, lifetime): (DisplayId, u64),
    moving: &[WindowId],
    in_flight: impl Fn(WindowId) -> bool,
    attempted: impl Fn(WindowId) -> bool,
) -> ReturnPlan {
    let mut plan = ReturnPlan::default();
    let returns = displays.get(id).is_some_and(|d| {
        d.lifetime == lifetime && d.ended.is_some_and(EndReason::returns_handovers)
    });
    if returns {
        plan.deferred = moving.iter().copied().filter(|&w| !attempted(w)).collect();
    }
    for target in displays.handovers_at_end(id) {
        let window = target.window_id;
        if moving.contains(&window) {
            continue;
        }
        if in_flight(window) {
            plan.taken_back.push(window);
        } else if !attempted(window) {
            plan.targets.push(target);
        }
    }
    plan.missing = end_transactions
        .get(id, lifetime)
        .map(agent_screen_model::end_transaction::EndDisplayTransaction::returning_ids)
        .unwrap_or_default();
    plan.missing.retain(|w| {
        !moving.contains(w)
            && !plan.targets.iter().any(|t| t.window_id == *w)
            && !attempted(*w)
            && !in_flight(*w)
    });
    plan
}

/// How the end goes on after the look for the Transit Display.
#[derive(Debug, PartialEq)]
pub(crate) enum AfterLook {
    /// A Window Turn takes these windows meanwhile: plan the return again.
    Replan(Vec<WindowId>),
    /// The user took every window back meanwhile: only these panels, which
    /// the end now waits for, are left to return.
    PanelsOnly(Vec<WindowTarget>),
    Unchanged,
}

/// Decide it for `targets` of the ended display, and claim the panels the
/// look `found` before a host among `targets` settles.
pub(crate) fn after_look<H>(
    displays: &mut Displays<H>,
    end_transactions: &mut EndTransactions,
    claims: &mut PanelClaims,
    (id, lifetime): (DisplayId, u64),
    targets: &[WindowTarget],
    found: &[HostedPanel],
    attempted: impl Fn(WindowId) -> bool,
) -> AfterLook {
    let here = displays.get(id).is_some_and(|d| {
        targets
            .iter()
            .any(|t| d.records.get(&t.window_id).is_some_and(|r| r.target == *t))
    });
    let moving = displays.turn_leaving(id);
    if here && moving.is_empty() {
        return AfterLook::Unchanged;
    }
    let panels = with_hosts(displays, end_transactions, (id, lifetime), found.to_vec());
    let mut claimed = claim_panels_in(
        displays,
        end_transactions,
        claims,
        (id, lifetime),
        targets,
        &panels,
        attempted,
    );
    if !moving.is_empty() {
        return AfterLook::Replan(moving);
    }
    claimed.retain(|t| !targets.contains(t));
    AfterLook::PanelsOnly(claimed)
}
