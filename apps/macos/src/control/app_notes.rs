//! The App Notes methods (ADR 0037): `appNotesGet`, `appNotesSet` and
//! `appNotesDelete`. The `app_notes` tool calls them; Settings changes the
//! same notes through the instance store.

use super::agent::Args;
use super::agent::wire::{self, AppNotesDeleteParams, AppNotesSetParams};
use super::server::ControlError;
use agent_screen_mcp::protocol::ControlMethod;
use agent_screen_model::app_notes::{self, MAX_APPS, NOTE_MAX_BYTES};
use serde_json::{Value, json};

/// Answer one; `changed` says whether the notes changed, for Settings.
pub(super) fn handle(method: ControlMethod, p: &Args<'_>) -> Result<(Value, bool), ControlError> {
    let store = crate::state::store();
    let before = store.app_notes_revision();
    let reply = match method {
        // `{bundleId}` gives that app's note, null when it has none;
        // without it every note.
        ControlMethod::AppNotesGet => {
            if let Some(id) = wire::app_notes_get_params(p)? {
                match store.app_note(&id) {
                    Some(note) => note.to_json(),
                    None => json!({ "bundleId": id, "note": null, "source": null }),
                }
            } else {
                let notes = store.app_notes();
                json!({
                    "notes": notes.list().iter().map(app_notes::AppNote::to_json).collect::<Vec<_>>(),
                    "maxBytes": NOTE_MAX_BYTES,
                    "maxApps": MAX_APPS,
                    "learnedApps": notes.learned_count(),
                })
            }
        }
        // `{bundleId, note, append?}`: replace the note, or add its new
        // lines.
        ControlMethod::AppNotesSet => {
            let AppNotesSetParams {
                bundle_id: id,
                note: text,
                append,
            } = wire::app_notes_set_params(p)?;
            let (note, changed) = store
                .write_app_note(&id, &text, append)
                .map_err(|e| ControlError::invalid(e.to_string()))?;
            let mut reply = note.to_json();
            reply["changed"] = json!(changed);
            reply
        }
        // `{bundleId}` deletes that app's note, `resetDefaults` restores
        // what Agent Screen ships for it instead. Without `bundleId`:
        // every learned note, or with `resetDefaults` every note.
        ControlMethod::AppNotesDelete => {
            let AppNotesDeleteParams {
                bundle_id: target_bundle,
                reset_defaults: reset,
            } = wire::app_notes_delete_params(p)?;
            if let Some(id) = target_bundle {
                let (removed, now) = store.remove_app_note(&id, reset);
                let mut reply = json!({ "bundleId": id, "removed": removed });
                if let Some(note) = now {
                    reply["now"] = note.to_json();
                }
                reply
            } else {
                let cleared = store.update_app_notes(|notes| {
                    let count = notes.clear_learned();
                    if reset {
                        notes.reset_all();
                    }
                    count
                });
                json!({ "cleared": cleared, "resetDefaults": reset })
            }
        }
        other => {
            return Err(ControlError::invalid(format!(
                "unknown method {}",
                other.as_ref()
            )));
        }
    };
    Ok((reply, store.app_notes_revision() != before))
}
