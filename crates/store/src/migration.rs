use std::path::{Path, PathBuf};

use rusqlite::{Connection, TransactionBehavior};
use serde_json::{Value, json};

use crate::Scope;
use crate::part::now_ms;

/// The schema this version writes. Later versions only add to it, so an
/// older app reads a newer database.
pub const VERSION: i64 = 1;

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS record (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL,
    seal BLOB,
    updated_ms INTEGER NOT NULL
) WITHOUT ROWID;";

/// A JSON file of an earlier version, imported once into `key`.
#[derive(Clone, Debug)]
pub(super) struct Legacy {
    pub(super) key: &'static str,
    path: PathBuf,
    /// The record grants agents permissions (the Autonomy Mode). It is
    /// imported only into a database made for the first time, never into
    /// one made again after corruption or kept in memory beside one that
    /// exists: a stale file must not bring back what the user revoked.
    grants: bool,
    /// A bare JSON list is kept as `{"savedMs": <file's mtime>,
    /// "displays": <list>}`, so the ledger keeps the time that tells a
    /// ledger from before the Mac booted.
    stamp: bool,
}

/// Where earlier versions kept each record, by scope, for `instance`.
/// Some files had no suffix for the user's own app (`ledger.json`); the
/// others were named `default` for it (`autonomy-default.json`). Those are
/// the user's app's, so an instance named `default` imports only the files
/// that were its own alone (`ledger-default.json`).
pub(super) fn legacy_files(dir: &Path, scope: Scope, instance: Option<&str>) -> Vec<Legacy> {
    // macOS folders ignore case: `Default` names the same files.
    let named = |stem: &str, ext: &str| match instance {
        Some(i) if i.eq_ignore_ascii_case("default") => None,
        Some(i) => Some(format!("{stem}-{i}{ext}")),
        None => Some(format!("{stem}-default{ext}")),
    };
    let bare = |stem: &str| match instance {
        Some(i) => format!("{stem}-{i}.json"),
        None => format!("{stem}.json"),
    };
    let files: Vec<(&'static str, Option<String>)> = match scope {
        Scope::Instance => vec![
            ("autonomy", named("autonomy", ".json")),
            ("transit", named("transit", ".json")),
            ("reports", named("reports", ".json")),
            ("update-channel", named("update-channel", ".json")),
            ("update-told", named("update", ".json")),
            ("dismissed-phones", named("dismissed-phones", ".json")),
            ("desktop-picture", named("desktop-picture", ".txt")),
            ("serials", Some(bare("serials"))),
            ("bad-units", Some(bare("bad-units"))),
            ("mirrors", Some(bare("mirrors"))),
            ("ledger", Some(bare("ledger"))),
        ],
        Scope::Machine => vec![
            ("arrangements", Some("arrangements.json".into())),
            ("identities", Some("identities.json".into())),
        ],
    };
    files
        .into_iter()
        .filter_map(|(key, name)| {
            Some(Legacy {
                key,
                path: dir.join(name?),
                grants: key == "autonomy",
                stamp: key == "ledger",
            })
        })
        .collect()
}

/// Which legacy files a new database takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Import {
    All,
    /// All but the records that grant permissions (`Legacy::grants`).
    NoGrants,
}

/// Make the schema and import the legacy files, once. The version is read
/// again under the write lock: another process may have done it meanwhile.
/// A newer version than this one is left alone.
pub(super) fn migrate(
    conn: &mut Connection,
    legacy: &[Legacy],
    import: Import,
) -> rusqlite::Result<()> {
    let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if version >= VERSION {
        return Ok(());
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: i64 = tx.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if version < VERSION {
        tx.execute_batch(SCHEMA)?;
        if version == 0 {
            import_legacy(&tx, legacy, import)?;
        }
        tx.pragma_update(None, "user_version", VERSION)?;
    }
    tx.commit()
}

/// Each legacy file's text, verbatim, under its key, unless the key has a
/// record already. A grant only on `Import::All`; a stamped file's bare
/// list with its modification time.
fn import_legacy(conn: &Connection, legacy: &[Legacy], import: Import) -> rusqlite::Result<()> {
    for file in legacy {
        if file.grants && import == Import::NoGrants {
            continue;
        }
        let Some(text) = std::fs::read_to_string(&file.path).ok() else {
            continue;
        };
        let at = std::fs::metadata(&file.path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or_else(now_ms, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
        let text = match serde_json::from_str::<Value>(&text) {
            Ok(list @ Value::Array(_)) if file.stamp => {
                json!({ "savedMs": at, "displays": list }).to_string()
            }
            _ => text,
        };
        conn.execute(
            "INSERT OR IGNORE INTO record (key, value, seal, updated_ms) VALUES (?1, ?2, NULL, ?3)",
            rusqlite::params![file.key, text, at],
        )?;
    }
    Ok(())
}
