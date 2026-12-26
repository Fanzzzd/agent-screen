use super::{Display, DisplayId, WindowId};
use crate::ended::Endings;
#[cfg(not(test))]
use crate::prelude::*;
use crate::session::Sessions;
use crate::transit::Transit;
use crate::window_turn::Turns;
use alloc::collections::BTreeMap;

/// Canonical owners of windows eligible for Space regather (`window_id -> (display_id, pid)`).
pub type SpaceEligibleMap = BTreeMap<WindowId, (DisplayId, i32)>;

/// Snapshot of active records per `(display, window)`: `(display_lifetime,
/// record_serial, handing_over_serial, left)` so off-thread move lanes can
/// reject stale ownership, newer Hand Overs, or `left` marks atomically (#413).
pub type RecordSerialsMap = BTreeMap<(DisplayId, WindowId), (u64, u64, Option<u64>, bool)>;

/// Live unheld Agent Displays and their creation lifetimes.
pub type UnheldMap = BTreeMap<DisplayId, u64>;

/// Each live Agent Display an Agent Session uses, with the session's key.
pub type SessionDisplaysMap = BTreeMap<DisplayId, String>;

pub struct Displays<H> {
    pub list: Vec<Display<H>>,
    pub(super) next_lifetime: u64,
    /// The Agent Sessions using these displays: each one's live displays
    /// and Window Access (ADR 0016).
    pub sessions: Sessions,
    /// Why the last displays ended, and whose they were, kept after they
    /// are gone: the agent gets the reason, not "does not exist", for them
    /// (#326).
    pub endings: Endings,
    /// Optional shared snapshot updated automatically whenever window records
    /// or display states change (L3).
    pub(super) owners_sink:
        Option<alloc::sync::Arc<crate::host::RwLock<BTreeMap<WindowId, DisplayId>>>>,
    /// Optional shared snapshot of windows eligible for Space regather:
    /// canonical owner is a live virtual display not in Takeover, record not
    /// returned/given/left (`window_id -> (display_id, pid)`).
    pub(super) space_eligible_sink: Option<alloc::sync::Arc<crate::host::RwLock<SpaceEligibleMap>>>,
    /// Optional shared snapshot of active per-display record serials and
    /// handover markers (`(display_id, window_id) -> (lifetime, record_serial,
    /// handing_over_serial)`).
    pub(super) record_serials_sink: Option<alloc::sync::Arc<crate::host::RwLock<RecordSerialsMap>>>,
    /// Optional shared snapshot of `unheld_ids`, for code off the main
    /// thread that returns a window to one of them.
    pub(super) unheld_sink: Option<alloc::sync::Arc<crate::host::RwLock<UnheldMap>>>,
    /// Optional shared snapshot of `session_displays`, for the catches,
    /// which decide off the main thread (#702).
    pub(super) session_displays_sink:
        Option<alloc::sync::Arc<crate::host::RwLock<SessionDisplaysMap>>>,
    /// Every window's Window Turn: its holder's state, the session it goes
    /// back to and the sessions in line for it (ADR 0030).
    pub turns: Turns,
    /// The Transit Display and the user's windows waiting on it (ADR 0031).
    pub transit: Transit,
}

impl<H> Default for Displays<H> {
    fn default() -> Self {
        Self {
            list: Vec::new(),
            next_lifetime: 0,
            sessions: Sessions::default(),
            endings: Endings::new(),
            owners_sink: None,
            space_eligible_sink: None,
            record_serials_sink: None,
            unheld_sink: None,
            session_displays_sink: None,
            turns: Turns::default(),
            transit: Transit::default(),
        }
    }
}
