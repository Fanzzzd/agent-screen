//! One App Notes cache per Store. Window reads use the in-memory copy.
//! The instance's app is the only writer of this record.

use crate::Store;
use agent_screen_model::app_notes::{AppNote, AppNotes, NoteError};
use parking_lot::{Mutex, MutexGuard};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Default)]
pub(super) struct Notes {
    cache: OnceLock<Mutex<AppNotes>>,
    revision: AtomicU64,
}

impl Store {
    fn notes_cache(&self) -> MutexGuard<'_, AppNotes> {
        self.notes
            .cache
            .get_or_init(|| Mutex::new(self.get().unwrap_or_default()))
            .lock()
    }

    pub fn app_notes_revision(&self) -> u64 {
        self.notes.revision.load(Ordering::Relaxed)
    }

    pub fn app_note(&self, id: &str) -> Option<AppNote> {
        self.notes_cache().get(id)
    }

    pub fn app_notes(&self) -> AppNotes {
        self.notes_cache().clone()
    }

    pub fn write_app_note(
        &self,
        id: &str,
        text: &str,
        append: bool,
    ) -> Result<(AppNote, bool), NoteError> {
        self.change_app_notes(|notes| {
            if append {
                return notes.append(id, text);
            }
            let before = notes.get(id);
            let note = notes.set(id, text)?;
            let changed = before.as_ref() != Some(&note);
            Ok((note, changed))
        })
    }

    pub fn remove_app_note(&self, id: &str, reset: bool) -> (bool, Option<AppNote>) {
        self.update_app_notes(|notes| {
            let removed = if reset {
                notes.reset(id)
            } else {
                notes.delete(id)
            };
            (removed, notes.get(id))
        })
    }

    pub fn update_app_notes<T>(&self, edit: impl FnOnce(&mut AppNotes) -> T) -> T {
        let Ok(result) =
            self.change_app_notes::<_, std::convert::Infallible>(|notes| Ok(edit(notes)));
        result
    }

    /// Only publish a successful edit. Keep it in memory if storage is unavailable.
    pub(crate) fn change_app_notes<T, E>(
        &self,
        edit: impl FnOnce(&mut AppNotes) -> Result<T, E>,
    ) -> Result<T, E> {
        let mut cache = self.notes_cache();
        let mut notes = cache.clone();
        let result = edit(&mut notes)?;
        if notes != *cache {
            if !self.put(&notes) {
                tracing::warn!("app notes: couldn't save them; they last until the app quits");
            }
            *cache = notes;
            self.notes.revision.fetch_add(1, Ordering::Relaxed);
        }
        Ok(result)
    }
}
