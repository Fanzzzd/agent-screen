//! The App Notes methods: `appNotesGet`, `appNotesSet` and `appNotesDelete`,
//! answered from the instance's store on every platform.

use super::Object;
use crate::protocol::{
    AppNotesDeleteRequest, AppNotesGetRequest, AppNotesSetRequest, ControlMethod, parse,
};
use agent_screen_model::app_notes::{self, AppNote, MAX_APPS, NOTE_MAX_BYTES, NoteError};
use agent_screen_store::Store;
use serde_json::{Value, json};

/// Answer one; the flag says whether the notes changed. An error says what
/// is invalid in the request.
pub fn answer_app_notes(
    store: &Store,
    method: ControlMethod,
    params: &Object,
) -> Result<(Value, bool), String> {
    let before = store.app_notes_revision();
    let bundle_id = |id: &str| app_notes::bundle_id(id).map_err(|e| e.to_string());
    let reply = match method {
        ControlMethod::AppNotesGet => {
            if let Some(id) = parse::<AppNotesGetRequest>(params)?.bundle_id {
                let id = bundle_id(&id)?;
                match store.app_note(&id) {
                    Some(note) => note.to_json(),
                    None => json!({ "bundleId": id, "note": null, "source": null }),
                }
            } else {
                let notes = store.app_notes();
                json!({
                    "notes": notes.list().iter().map(AppNote::to_json).collect::<Vec<_>>(),
                    "maxBytes": NOTE_MAX_BYTES,
                    "maxApps": MAX_APPS,
                    "learnedApps": notes.learned_count(),
                })
            }
        }
        ControlMethod::AppNotesSet => {
            let request: AppNotesSetRequest = parse(params)?;
            let (note, changed) = store
                .write_app_note(
                    &bundle_id(&request.bundle_id)?,
                    &request.note,
                    request.append,
                )
                .map_err(|e| e.to_string())?;
            let mut reply = note.to_json();
            reply["changed"] = json!(changed);
            reply
        }
        ControlMethod::AppNotesDelete => {
            let request: AppNotesDeleteRequest = parse(params)?;
            let id = bundle_id(&request.bundle_id)?;
            let (removed, now) = store
                .remove_app_note(&id, request.reset_defaults)
                .map_err(|e| NoteError::from(e).to_string())?;
            let mut reply = json!({ "bundleId": id, "removed": removed });
            if let Some(note) = now {
                reply["now"] = note.to_json();
            }
            reply
        }
        other => {
            return Err(format!("unknown method {}", other.as_ref()));
        }
    };
    Ok((reply, store.app_notes_revision() != before))
}
