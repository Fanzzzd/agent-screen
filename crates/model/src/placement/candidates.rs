//! Candidate partitioning for `place_window` (#694): separates movable
//! document windows from out-of-process hosted open/save panels whose empty
//! host proxy is absent from the app's `AXWindows`.

#[cfg(not(test))]
use crate::prelude::*;

/// Classification of a matching on-screen window considered by `place_window`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowKind {
    /// A regular layer-0 document window that Accessibility can move.
    Document,
    /// An out-of-process hosted panel (such as `NSOpenPanel` drawn by
    /// `openAndSavePanelService.xpc`) whose host proxy Accessibility cannot
    /// move.
    HostedPanel,
}

/// Minimal descriptor of a matching window for candidate selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CandidateWindow {
    pub window_id: u32,
    pub kind: WindowKind,
}

/// Result of partitioning matching candidates for `place_window`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CandidatePlan {
    /// One or more movable document windows in original front-to-back order
    /// (indices into the input slice), with any hosted panels skipped.
    Movable {
        indices: Vec<usize>,
        skipped_panels: Vec<u32>,
    },
    /// The caller explicitly requested `window_id`, which is an unmovable
    /// hosted panel.
    ExplicitHostedPanel { window_id: u32 },
    /// Every matching candidate was an unmovable hosted panel; no movable
    /// document window matched.
    OnlyHostedPanels { panel_ids: Vec<u32> },
    /// No candidates matched at all.
    None,
}

/// Partition matching on-screen windows for `place_window`.
///
/// An explicit `window_id` pointing to a hosted panel returns
/// [`CandidatePlan::ExplicitHostedPanel`] so callers report the unmovable-panel
/// reason instead of failing inside Accessibility. An app-name search skips
/// hosted panels in favor of movable document windows, returning
/// [`CandidatePlan::OnlyHostedPanels`] when none exists.
pub fn select_candidates(wanted: Option<i64>, candidates: &[CandidateWindow]) -> CandidatePlan {
    if candidates.is_empty() {
        return CandidatePlan::None;
    }
    if let Some(wid) = wanted {
        let Some((idx, found)) = candidates
            .iter()
            .enumerate()
            .find(|(_, c)| i64::from(c.window_id) == wid)
        else {
            return CandidatePlan::None;
        };
        return match found.kind {
            WindowKind::Document => CandidatePlan::Movable {
                indices: vec![idx],
                skipped_panels: Vec::new(),
            },
            WindowKind::HostedPanel => CandidatePlan::ExplicitHostedPanel {
                window_id: found.window_id,
            },
        };
    }
    let mut indices = Vec::new();
    let mut skipped_panels = Vec::new();
    for (idx, candidate) in candidates.iter().enumerate() {
        match candidate.kind {
            WindowKind::Document => indices.push(idx),
            WindowKind::HostedPanel => skipped_panels.push(candidate.window_id),
        }
    }
    if indices.is_empty() {
        CandidatePlan::OnlyHostedPanels {
            panel_ids: skipped_panels,
        }
    } else {
        CandidatePlan::Movable {
            indices,
            skipped_panels,
        }
    }
}
