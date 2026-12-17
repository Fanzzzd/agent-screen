use crate::model::{DisplayId, Rect};
#[cfg(not(test))]
use crate::prelude::*;

/// Reconciles geometric display placement with explicit placement/handover
/// records (#204). While a window sits on any virtual display (`on_virtual`),
/// its active `recorded_owner` wins over transient viewport shifts; once the
/// window returns to the user's physical screen (`!on_virtual`), geometry wins
/// so strays and user-returned windows behave normally.
pub fn resolve_display_owner(
    geom_display: Option<DisplayId>,
    on_virtual: bool,
    recorded_owner: Option<DisplayId>,
) -> Option<DisplayId> {
    if !on_virtual {
        return None;
    }
    recorded_owner.or(geom_display)
}

/// Whether a window with global `bounds` belongs to `area` when the other
/// online displays cover `others`: it intersects `area`, and no other display
/// contains its center instead.
pub fn window_belongs_to_area(bounds: &Rect, area: &Rect, others: &[Rect]) -> bool {
    let center = bounds.mid();
    bounds.intersects(area) && (area.contains(center) || !others.iter().any(|o| o.contains(center)))
}

/// The display a window with global `bounds` belongs to among `displays`:
/// the one holding its center, or else, with its center off every display,
/// the first it overlaps. The same rule `effective_agent_display` applies by
/// geometry, so asking whose window it is and moving it agree (#414).
pub fn display_holding(bounds: &Rect, displays: &[(DisplayId, Rect)]) -> Option<DisplayId> {
    let center = bounds.mid();
    if let Some(&(id, _)) = displays
        .iter()
        .find(|(_, area)| area.contains(center) && bounds.intersects(area))
    {
        return Some(id);
    }
    displays.iter().find_map(|&(id, area)| {
        let others: Vec<Rect> = displays
            .iter()
            .filter(|&&(other, _)| other != id)
            .map(|&(_, r)| r)
            .collect();
        window_belongs_to_area(bounds, &area, &others).then_some(id)
    })
}

/// Single source of truth for which virtual Agent Display owns a window
/// (#204, ADR 0018), plus the display rect its local coordinates are relative
/// to. `displays` lists every online display as `(id, area, is_agent_virtual)`.
///
/// - A window whose geometry places it on a user screen (`!is_agent_virtual`)
///   belongs to no Agent Display (`None`).
/// - While a window sits geometrically on any virtual Agent Display
///   (`is_agent_virtual`), an active `recorded_owner` wins over geometry across
///   every caller.
pub fn effective_agent_display(
    bounds: &Rect,
    displays: &[(DisplayId, Rect, bool)],
    recorded_owner: Option<DisplayId>,
) -> Option<(DisplayId, Rect)> {
    let center = bounds.mid();
    let mut geom = displays
        .iter()
        .copied()
        .find(|&(_, area, _)| area.contains(center) && bounds.intersects(&area));
    if geom.is_none() {
        for &(id, area, is_agent) in displays {
            let others: Vec<Rect> = displays
                .iter()
                .filter(|&&(oid, _, _)| oid != id)
                .map(|&(_, r, _)| r)
                .collect();
            if window_belongs_to_area(bounds, &area, &others) {
                geom = Some((id, area, is_agent));
                break;
            }
        }
    }
    let (geom_id, geom_area, on_virtual) = geom?;
    let owner = resolve_display_owner(on_virtual.then_some(geom_id), on_virtual, recorded_owner)?;
    let base = if owner == geom_id {
        geom_area
    } else {
        displays
            .iter()
            .find(|&&(id, _, _)| id == owner)
            .map_or(geom_area, |&(_, area, _)| area)
    };
    Some((owner, base))
}
