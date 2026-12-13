//! The side of the user's screens Agent Displays park on (ADR 0026), and
//! whether it follows Universal Control (Auto) or the user's pick
//! (Manual). Kept in `park-side-<instance>.json` in the state folder, so
//! the e2e instance never changes the developer's side.
//!
//! The file holds `{"side": "left" | "right", "mode": "auto" | "manual"}`
//! (`arrangement::ParkSetting`). `side` is always the side in effect:
//! AeroSpace's closet reads it from the default instance's file and moves
//! to the same side. No file, or one without `mode`, is Auto.
//!
//! It stays a file, outside the store (ADR 0035): AeroSpace reads it.

use agent_screen_model::arrangement::{ParkSetting, Side};
use agent_screen_model::uc::Diagnosis;
use std::path::PathBuf;

fn path() -> PathBuf {
    let instance = agent_screen_mcp::endpoint::instance().unwrap_or_else(|| "default".into());
    agent_screen_mcp::endpoint::state_dir().join(format!("park-side-{instance}.json"))
}

/// The setting in the file, Auto on the right without one.
pub(crate) fn load() -> ParkSetting {
    ParkSetting::parse(std::fs::read_to_string(path()).ok().as_deref())
}

/// Whether the file exists: Auto writes it the first time it finds a peer
/// side, even when that is the side in effect, so AeroSpace's closet
/// follows.
pub(crate) fn saved() -> bool {
    path().exists()
}

/// Write the setting beside the file and rename it in, so AeroSpace never
/// reads half of one.
pub(crate) fn save(setting: ParkSetting) {
    let path = path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).ok();
    }
    let temp = path.with_extension(format!("json.{}", std::process::id()));
    let written =
        std::fs::write(&temp, setting.to_json()).and_then(|()| std::fs::rename(&temp, &path));
    if let Err(error) = written {
        std::fs::remove_file(&temp).ok();
        log::warn!("park side: {}: {error}", path.display());
    }
}

/// The side Universal Control's stored links ask for, read now. Off the
/// main thread: it reads CoreGraphics and `CFPreferences`.
///
/// A test build on the e2e instance takes a made-up peer from
/// `AGENTSCREEN_TEST_UC_PEER` (`left`, `right` or `none`), so scripts don't
/// depend on the developer's own link.
pub(crate) fn recommended() -> Option<Side> {
    if let Some(peer) = test_peer() {
        return peer.side().map(Side::other);
    }
    let snapshot = crate::mac::uc::snapshot(&std::collections::HashMap::new());
    recommended_in(&snapshot.diagnoses)
}

pub(crate) fn recommended_in(diagnoses: &[Diagnosis]) -> Option<Side> {
    if let Some(peer) = test_peer() {
        return peer.side().map(Side::other);
    }
    agent_screen_model::uc::recommended_side(diagnoses)
}

/// The made-up peer of a test build on the e2e instance.
#[derive(Clone, Copy)]
enum TestPeer {
    Absent,
    On(Side),
}

impl TestPeer {
    fn side(self) -> Option<Side> {
        match self {
            Self::Absent => None,
            Self::On(side) => Some(side),
        }
    }
}

/// The test peer the environment names, if this is a test build on the e2e
/// instance.
fn test_peer() -> Option<TestPeer> {
    if !cfg!(debug_assertions) || agent_screen_mcp::endpoint::instance().as_deref() != Some("e2e") {
        return None;
    }
    let value = std::env::var("AGENTSCREEN_TEST_UC_PEER").ok()?;
    match value.trim() {
        "none" | "" => Some(TestPeer::Absent),
        other => Side::parse(other).map(TestPeer::On),
    }
}
