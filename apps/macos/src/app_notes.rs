//! App Notes (ADR 0037): the instance's notes on operating Mac apps, kept
//! in its store (`state`, ADR 0035) and in memory, so a window read adds
//! its app's note without a database read. The rules are in
//! `agent_screen_model::app_notes`.
//!
//! Only this process writes the instance's record, so the copy in memory
//! stays the stored one. Every change bumps `revision`, which Settings
//! watches.

use agent_screen_model::app_notes::{AppNote, AppNotes, NoteError};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

fn cache() -> MutexGuard<'static, AppNotes> {
    static CACHE: OnceLock<Mutex<AppNotes>> = OnceLock::new();
    CACHE
        .get_or_init(|| Mutex::new(crate::state::store().get().unwrap_or_default()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

static REVISION: AtomicU64 = AtomicU64::new(0);

/// Counts changes since launch.
pub(crate) fn revision() -> u64 {
    REVISION.load(Ordering::Relaxed)
}

/// The note app `bundle_id` shows.
pub(crate) fn get(bundle_id: &str) -> Option<AppNote> {
    cache().get(bundle_id)
}

/// Every app's note, and the notes themselves for counts.
pub(crate) fn all() -> AppNotes {
    cache().clone()
}

/// Run `change` on the notes and save them when it succeeds.
pub(crate) fn change<T>(
    change: impl FnOnce(&mut AppNotes) -> Result<T, NoteError>,
) -> Result<T, NoteError> {
    let mut cache = cache();
    let mut notes = cache.clone();
    let result = change(&mut notes)?;
    if notes != *cache {
        if !crate::state::store().put(&notes) {
            log::warn!("app notes: couldn't save them; they last until the app quits");
        }
        *cache = notes;
        REVISION.fetch_add(1, Ordering::Relaxed);
    }
    Ok(result)
}

/// The note to send with a window of app `bundle_id`, as a reply's
/// `appNote`.
pub(crate) fn reply_value(bundle_id: Option<&str>) -> Option<serde_json::Value> {
    get(bundle_id?).map(|note| note.to_json())
}
