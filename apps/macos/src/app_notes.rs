//! App Notes (ADR 0037): the instance's notes on operating Mac apps, kept
//! in its store (`state`, ADR 0035) and in memory, so a window read adds
//! its app's note without a database read. The rules are in
//! `agent_screen_model::app_notes`.
//!
//! Only this process writes the instance's record, so the copy in memory
//! stays the stored one. Every change bumps `revision`, which Settings
//! watches.

use agent_screen_model::app_notes::{AppNote, AppNotes, NoteError};
use parking_lot::{Mutex, MutexGuard};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

fn cache() -> MutexGuard<'static, AppNotes> {
    static CACHE: OnceLock<Mutex<AppNotes>> = OnceLock::new();
    CACHE
        .get_or_init(|| Mutex::new(crate::state::store().get().unwrap_or_default()))
        .lock()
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
    try_change(change)
}

/// Run an infallible mutation on the notes and save them when they change.
pub(crate) fn update<T>(mutate: impl FnOnce(&mut AppNotes) -> T) -> T {
    let Ok(value) = try_change::<T, std::convert::Infallible>(|notes| Ok(mutate(notes)));
    value
}

fn try_change<T, E>(mutate: impl FnOnce(&mut AppNotes) -> Result<T, E>) -> Result<T, E> {
    let mut cache = cache();
    let mut notes = cache.clone();
    let result = mutate(&mut notes)?;
    if notes != *cache {
        if !crate::state::store().put(&notes) {
            tracing::warn!("app notes: couldn't save them; they last until the app quits");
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
