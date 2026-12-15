//! The App Notes methods (ADR 0037): `appNotesGet`, `appNotesSet` and
//! `appNotesDelete`. The `app_notes` tool calls them; Settings changes the
//! same notes through `crate::app_notes`.

use super::agent::Args;
use super::agent::wire::{self, AppNotesDeleteParams, AppNotesSetParams};
use super::server::ControlError;
use agent_screen_mcp::protocol::ControlMethod;
use agent_screen_model::app_notes::{self, MAX_APPS, NOTE_MAX_BYTES};
use serde_json::{Value, json};

/// Answer one; `changed` says whether the notes changed, for Settings.
pub(super) fn handle(method: ControlMethod, p: &Args<'_>) -> Result<(Value, bool), ControlError> {
    let before = crate::app_notes::revision();
    let reply = match method {
        // `{bundleId}` gives that app's note, null when it has none;
        // without it every note.
        ControlMethod::AppNotesGet => {
            if let Some(id) = wire::app_notes_get_params(p)? {
                match crate::app_notes::get(&id) {
                    Some(note) => note.to_json(),
                    None => json!({ "bundleId": id, "note": null, "source": null }),
                }
            } else {
                let notes = crate::app_notes::all();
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
            let (note, changed) = crate::app_notes::change(|notes| {
                if append {
                    notes.append(&id, &text)
                } else {
                    let before = notes.get(&id);
                    let note = notes.set(&id, &text)?;
                    let changed = before.as_ref() != Some(&note);
                    Ok((note, changed))
                }
            })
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
                let removed = crate::app_notes::change(|notes| {
                    Ok(if reset {
                        notes.reset(&id)
                    } else {
                        notes.delete(&id)
                    })
                })
                .unwrap_or(false);
                let mut reply = json!({ "bundleId": id, "removed": removed });
                if let Some(note) = crate::app_notes::get(&id) {
                    reply["now"] = note.to_json();
                }
                reply
            } else {
                let cleared = crate::app_notes::change(|notes| {
                    let count = notes.clear_learned();
                    if reset {
                        notes.reset_all();
                    }
                    Ok(count)
                })
                .unwrap_or(0);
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
    Ok((reply, crate::app_notes::revision() != before))
}
