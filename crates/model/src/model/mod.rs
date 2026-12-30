//! Agent Displays and what Agent Screen knows about them, independent of the
//! platform. The vocabulary follows CONTEXT.md.
//!
//! `H` is the platform's handle that keeps a display alive. Tests use `()`.

#[cfg(not(test))]
use crate::prelude::*;
mod display;
mod displays;
mod displays_access;
mod displays_apps;
mod displays_finish;
mod displays_handover;
mod displays_kept;
mod displays_lifecycle;
mod displays_placement;
mod displays_records;
mod displays_transit;
mod geometry;
mod serials;
mod types;

pub use crate::request::{ControlAsk, Wait};
pub use display::Display;
pub use displays::{Displays, RecordSerialsMap, SessionDisplaysMap, SpaceEligibleMap, UnheldMap};
pub use displays_apps::{AppHandOn, At, Found, HandOn};
pub use displays_finish::{Finish, LastCall};
pub use displays_kept::Kept;
pub use displays_transit::TransitCandidate;
pub use geometry::{
    FrameRequest, Placed, PlacedInShot, Rect, frame_in_shot, shot_scale, usable_area,
};
pub use serials::{
    HELP_STEP_CHARS, HELP_STEPS, SIZE_SLOTS, SerialBook, SerialSizes, heard_apps, help_steps,
    lowest_free_serial,
};
pub use types::{
    AgentPointer, DisplayKind, DisplayRole, Disposition, EndReason, Fate, GivenBack, Home,
    Lifetime, Moved, Origin, Owner, Record, Ticket, WindowTarget, default_fate,
};

pub type DisplayId = u32;
pub type WindowId = u32;

/// Claude scales down any image over 1568 px on its long edge or about
/// 1.15 megapixels, and then reads coordinates in the smaller image. The
/// default display fits that budget, so screenshot pixels are points.
pub const DEFAULT_SIZE: (f64, f64) = (1280.0, 800.0);

// MARK: Where an app's windows are

/// The Agent Displays to point the user at when they bring an app to the
/// front: every one its windows are on, when it has a window and none is
/// on the user's screens (#51). Each entry is the Agent Display a window
/// is on, or None for a window on the user's screens. Empty otherwise.
pub fn only_on_agent_displays(windows: &[Option<DisplayId>]) -> Vec<DisplayId> {
    if windows.is_empty() || windows.iter().any(Option::is_none) {
        return Vec::new();
    }
    let mut ids: Vec<DisplayId> = windows.iter().flatten().copied().collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

#[cfg(test)]
mod tests;
