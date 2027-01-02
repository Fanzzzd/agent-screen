//! One App Notes cache per Store. Window reads use the in-memory copy.
//! The instance's app is the only writer of this record.

use crate::{Store, Unreadable};
use agent_screen_model::app_notes::{AppNote, AppNotes, NoteError};
use parking_lot::{Mutex, MutexGuard};
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Default)]
pub(super) struct Notes {
    cache: Mutex<Option<AppNotes>>,
    revision: AtomicU64,
}

impl Store {
    fn notes_cache(&self) -> MutexGuard<'_, Option<AppNotes>> {
        let mut cache = self.notes.cache.lock();
        if cache.is_none() {
            *cache = self.try_get().ok().map(Option::unwrap_or_default);
        }
        cache
    }

    pub fn app_notes_revision(&self) -> u64 {
        self.notes.revision.load(Ordering::Relaxed)
    }

    pub fn app_note(&self, id: &str) -> Option<AppNote> {
        match &*self.notes_cache() {
            Some(notes) => notes.get(id),
            None => AppNotes::default().get(id),
        }
    }

    pub fn app_notes(&self) -> AppNotes {
        self.notes_cache().clone().unwrap_or_default()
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

    pub fn remove_app_note(
        &self,
        id: &str,
        reset: bool,
    ) -> Result<(bool, Option<AppNote>), Unreadable> {
        self.update_app_notes(|notes| {
            let removed = if reset {
                notes.reset(id)
            } else {
                notes.delete(id)
            };
            (removed, notes.get(id))
        })
    }

    pub fn update_app_notes<T>(
        &self,
        edit: impl FnOnce(&mut AppNotes) -> T,
    ) -> Result<T, Unreadable> {
        self.change_app_notes(|notes| Ok(edit(notes)))
    }

    /// Only publish a successful edit. Keep it in memory if storage is unavailable.
    pub(crate) fn change_app_notes<T, E: From<Unreadable>>(
        &self,
        edit: impl FnOnce(&mut AppNotes) -> Result<T, E>,
    ) -> Result<T, E> {
        let mut cache = self.notes_cache();
        let cache = cache.as_mut().ok_or(Unreadable)?;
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
