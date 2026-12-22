//! Out-of-process hosted panel filtering and `NO_SUCH_WINDOW` fallback helpers
//! for `place_window` (#694).

use super::super::access::handover::NO_SUCH_WINDOW;
use super::strays::{AppIds, is_named};
use crate::control::server::ControlError;
use crate::mac::windows;
use crate::model::{DisplayId, WindowTarget};
use agent_screen_model::placement::{
    CandidatePlan, CandidateWindow, NamedApp, WindowKind, select_candidates,
};
use std::collections::HashSet;

/// Filter matching windows through `agent_screen_model::placement::select_candidates`,
/// dropping out-of-process hosted open/save panels whose host proxy
/// Accessibility cannot move. Returns `(movable_items, skipped_panel_ids)`.
pub(in crate::control::agent) fn filter_movable<T>(
    wanted: Option<i64>,
    items: Vec<T>,
    window_id: impl Fn(&T) -> u32,
    hosted_panels: &HashSet<u32>,
) -> (Vec<T>, Vec<u32>) {
    let descriptors: Vec<CandidateWindow> = items
        .iter()
        .map(|item| {
            let wid = window_id(item);
            CandidateWindow {
                window_id: wid,
                kind: if hosted_panels.contains(&wid) {
                    WindowKind::HostedPanel
                } else {
                    WindowKind::Document
                },
            }
        })
        .collect();
    match select_candidates(wanted, &descriptors) {
        CandidatePlan::Movable {
            indices,
            skipped_panels,
        } => {
            let mut slots: Vec<Option<T>> = items.into_iter().map(Some).collect();
            let movable = indices
                .into_iter()
                .filter_map(|i| slots[i].take())
                .collect();
            (movable, skipped_panels)
        }
        CandidatePlan::ExplicitHostedPanel { window_id } => (Vec::new(), vec![window_id]),
        CandidatePlan::OnlyHostedPanels { panel_ids } => (Vec::new(), panel_ids),
        CandidatePlan::None => (Vec::new(), Vec::new()),
    }
}

/// Whether a window-move failure came from Accessibility finding no movable
/// `AXWindow` for the target (`MoveError::NoWindow`, #694).
pub(in crate::control::agent) fn is_no_such_window_error(error: &str) -> bool {
    error.contains("no such window")
}

/// Strip the internal `NO_SUCH_WINDOW` code before returning an error to an
/// agent so wire error codes stay unchanged.
pub(in crate::control::agent) fn normalize_no_such_window(err: ControlError) -> ControlError {
    if err.code == NO_SUCH_WINDOW {
        ControlError::failed(err.message)
    } else {
        err
    }
}

/// Whether a `NO_SUCH_WINDOW` move failure may fall back to another candidate
/// window or to held/put-away windows (#694).
///
/// Never falls back when the caller pinned a `window_id` or passed
/// `user_instruction` (`has_user_words`), because ADR 0011 binds one-time user
/// consent to the single selected window.
pub(in crate::control::agent) fn can_fallback_after_no_such_window(
    err: &ControlError,
    has_user_words: bool,
    wanted: Option<i64>,
) -> bool {
    err.code == NO_SUCH_WINDOW && !has_user_words && wanted.is_none()
}

/// Collect movable windows of the app on the user's screen, spares, Transit
/// Display, or unheld Agent Displays, skipping out-of-process hosted panels
/// (#694). Blocking.
pub(in crate::control::agent) fn collect_candidates(
    id: DisplayId,
    wanted: Option<i64>,
    matcher: Option<&NamedApp>,
    spares: &[DisplayId],
    unheld: &[DisplayId],
) -> Vec<(windows::Window, Option<String>)> {
    let hosted_panels = windows::hosted_panel_ids();
    let mut ids = AppIds::default();
    let mut raw = Vec::new();
    for w in windows::all() {
        if w.layer == 0
            && (windows::display_role(&w).accepts_window_request()
                || windows::on_any(&w.bounds, spares))
            && is_named(&w, wanted, matcher, &mut ids)
        {
            let bundle = ids.of(w.target.pid).1.clone();
            raw.push((w, bundle));
        }
    }
    let (movable, skipped) =
        filter_movable(wanted, raw, |(w, _)| w.target.window_id, &hosted_panels);
    if !skipped.is_empty() {
        tracing::info!(
            "display {id}: place_window skipped out-of-process hosted panel(s) {skipped:?}"
        );
    }
    for (w, _) in &movable {
        if windows::on_any(&w.bounds, unheld) {
            tracing::info!(
                "display {id}: place_window found window {} ({}) on a display no session holds; it goes as the user's window, by the Autonomy Mode or the card",
                w.target.window_id,
                w.app
            );
        }
    }
    movable
}

/// Find a movable window `wanted` already on display `id`, returning `None` if
/// it is an out-of-process hosted panel (#694) so `place_window` reports the
/// unmovable-panel reason instead of failing inside `frame_window`. Blocking.
pub(in crate::control::agent) fn own_movable_on_display(
    id: DisplayId,
    wanted: i64,
) -> Option<windows::Window> {
    let hosted_panels = windows::hosted_panel_ids();
    let on = windows::on_display(id);
    let framed = agent_screen_model::placement::frame_in_place(
        Some(wanted),
        on.iter().map(|w| w.target.window_id),
    )?;
    if hosted_panels.contains(&framed) {
        return None;
    }
    on.into_iter().find(|w| w.target.window_id == framed)
}

/// Collect movable matching windows on the session's other Agent Displays,
/// skipping out-of-process hosted panels (#694). Returns empty when an app
/// search already has a movable document window on `id`. Blocking.
pub(in crate::control::agent) fn collect_own_display_windows(
    id: DisplayId,
    others: &[DisplayId],
    wanted: Option<i64>,
    matcher: Option<&NamedApp>,
) -> Vec<(DisplayId, WindowTarget)> {
    let hosted_panels = windows::hosted_panel_ids();
    let mut ids = AppIds::default();
    // The app has a movable window here already: that one is what the agent
    // means, as before ADR 0016.
    if wanted.is_none()
        && windows::on_display(id).iter().any(|w| {
            w.layer == 0
                && !hosted_panels.contains(&w.target.window_id)
                && is_named(w, None, matcher, &mut ids)
        })
    {
        return Vec::new();
    }
    let mut found = Vec::new();
    for &o in others {
        for w in windows::on_display(o) {
            if (wanted.is_some() || w.layer == 0) && is_named(&w, wanted, matcher, &mut ids) {
                found.push((o, w.target));
            }
        }
    }
    let (movable, _) = filter_movable(wanted, found, |(_, t)| t.window_id, &hosted_panels);
    movable
}

/// Pick the first matching movable stray window, skipping out-of-process
/// hosted panels (#694). Blocking.
pub(in crate::control::agent) fn pick_movable_stray(
    wanted: Option<i64>,
    strays: Vec<windows::Window>,
    matcher: Option<&NamedApp>,
) -> Option<windows::Window> {
    let hosted_panels = windows::hosted_panel_ids();
    let mut ids = AppIds::default();
    let matched: Vec<windows::Window> = strays
        .into_iter()
        .filter(|w| is_named(w, wanted, matcher, &mut ids))
        .collect();
    let (movable, _) = filter_movable(wanted, matched, |w| w.target.window_id, &hosted_panels);
    movable.into_iter().next()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_hosted_panels_for_candidates_and_held_windows() {
        let hosted = HashSet::from([47463u32]);
        let (movable, skipped) = filter_movable(None, vec![47463u32, 34803u32], |&id| id, &hosted);
        assert_eq!(movable, vec![34803]);
        assert_eq!(skipped, vec![47463]);

        // Orphan panel alone on Review or unheld display yields empty movable
        // list so held_window falls through to put_away / reopen_for_place.
        let (movable, skipped) = filter_movable(None, vec![47463u32], |&id| id, &hosted);
        assert!(movable.is_empty());
        assert_eq!(skipped, vec![47463]);

        // Explicit window_id for a hosted panel is rejected instead of moved.
        let (movable, skipped) =
            filter_movable(Some(47463), vec![47463u32, 34803u32], |&id| id, &hosted);
        assert!(movable.is_empty());
        assert_eq!(skipped, vec![47463]);
    }

    #[test]
    fn recognizes_accessibility_no_such_window_messages() {
        assert!(is_no_such_window_error(
            "Accessibility refused: no such window"
        ));
        assert!(is_no_such_window_error(
            "AeroSpace refused (not found) and Accessibility refused (no such window)"
        ));
        assert!(!is_no_such_window_error("the user declined"));
        assert!(!is_no_such_window_error("cancelled"));
    }

    #[test]
    fn normalize_strips_internal_no_such_window_code() {
        let internal = ControlError::with_code(NO_SUCH_WINDOW, "could not move: no such window");
        let external = normalize_no_such_window(internal);
        assert_eq!(external.code, "failed");
        assert_eq!(external.message, "could not move: no such window");
    }

    #[test]
    fn no_such_window_fallback_respects_user_words_and_wanted_id() {
        let no_window = ControlError::with_code(NO_SUCH_WINDOW, "could not move: no such window");
        let declined = ControlError::failed("the user declined");

        assert!(can_fallback_after_no_such_window(&no_window, false, None));
        assert!(!can_fallback_after_no_such_window(&no_window, true, None));
        assert!(!can_fallback_after_no_such_window(
            &no_window,
            false,
            Some(47463)
        ));
        assert!(!can_fallback_after_no_such_window(
            &no_window,
            true,
            Some(47463)
        ));
        assert!(!can_fallback_after_no_such_window(&declined, false, None));
    }
}
