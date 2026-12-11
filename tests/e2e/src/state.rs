use crate::{Value, instance};
use anyhow::{Result, bail};
use std::path::{Path, PathBuf};

/// The e2e instance's store (ADR 0035). Only the e2e instance's: no
/// script may write the user's Autonomy Mode (ADR 0025) or any other
/// record of theirs.
pub fn e2e_store() -> Result<agent_screen_store::Store> {
    if instance().as_deref() != Some("e2e") {
        bail!("the store is written only for AGENTSCREEN_INSTANCE=e2e");
    }
    Ok(agent_screen_store::Store::open(&support_dir(), Some("e2e")))
}

/// The state folder, where the app keeps its sockets and stores.
pub fn support_dir() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_default();
    Path::new(&home).join("Library/Application Support/Agent Screen")
}

/// The e2e instance's record `R`, as its store holds it.
pub fn e2e_record<R: agent_screen_store::Record>() -> Option<R> {
    e2e_store().ok()?.get::<R>()
}

/// Give the e2e instance `record` before it starts, or no record for
/// None, and return what its store held, for `put_back_record`.
pub fn swap_record<R: agent_screen_store::Record>(record: Option<&R>) -> Result<Option<R>> {
    let store = e2e_store()?;
    let before = store.get::<R>();
    let done = match record {
        Some(record) => store.put(record),
        None => store.remove::<R>(),
    };
    if !done {
        bail!("couldn't write the e2e instance's {} record", R::KEY);
    }
    Ok(before)
}

/// Put back what `swap_record` found: the record, or none.
pub fn put_back_record<R: agent_screen_store::Record>(before: Option<R>) {
    let Ok(store) = e2e_store() else {
        return;
    };
    match before {
        Some(record) => store.put(&record),
        None => store.remove::<R>(),
    };
}

/// The user's own app's record `key`, its text and when it was written,
/// read from its store read-only: a script never writes it, and a store
/// that isn't there stays so.
pub fn user_record(key: &str) -> Option<(String, i64)> {
    agent_screen_store::Store::open(&support_dir(), None)
        .dump()
        .scopes
        .into_iter()
        .find(|s| s.scope == agent_screen_store::Scope::Instance)?
        .rows
        .into_iter()
        .find(|r| r.key == key)
        .map(|r| (r.value, r.updated_ms))
}

/// The Autonomy Mode record's text, verbatim.
struct StoredAutonomy(String);

impl agent_screen_store::Record for StoredAutonomy {
    const KEY: &'static str = "autonomy";
    const SCOPE: agent_screen_store::Scope = agent_screen_store::Scope::Instance;
    fn decode(text: &str) -> Option<Self> {
        Some(StoredAutonomy(text.into()))
    }
    fn encode(&self) -> String {
        self.0.clone()
    }
}

/// The e2e instance's seal key (ADR 0036): a debug build keeps it in a
/// file, so a script seals the e2e instance's Autonomy Mode as the app
/// does. Only the e2e instance's.
pub fn e2e_sealer() -> Result<agent_screen_store::FileSealer> {
    if instance().as_deref() != Some("e2e") {
        bail!("the seal key is used only for AGENTSCREEN_INSTANCE=e2e");
    }
    Ok(agent_screen_store::FileSealer::open(
        &support_dir(),
        Some("e2e"),
    ))
}

/// The e2e instance's stored Autonomy Mode, as the app saved it.
pub fn stored_autonomy() -> Option<String> {
    e2e_store().ok()?.get::<StoredAutonomy>().map(|s| s.0)
}

/// The e2e instance's side setting (ADR 0026). Only the e2e instance's:
/// no script may write the user's, which AeroSpace's closet follows.
pub fn park_side_file() -> Result<PathBuf> {
    if instance().as_deref() != Some("e2e") {
        bail!("the side file is written only for AGENTSCREEN_INSTANCE=e2e");
    }
    let home = std::env::var("HOME").unwrap_or_default();
    Ok(Path::new(&home).join("Library/Application Support/Agent Screen/park-side-e2e.json"))
}

/// Give the e2e instance `setting` as its stored Autonomy Mode before it
/// starts, and return what its store held, for `put_back_autonomy`.
pub fn set_autonomy_file(setting: &Value) -> Result<Option<String>> {
    let store = e2e_store()?;
    let before = store.get::<StoredAutonomy>().map(|s| s.0);
    if !store.put_sealed(&StoredAutonomy(setting.to_string()), &e2e_sealer()?) {
        bail!("couldn't write the e2e instance's Autonomy Mode");
    }
    Ok(before)
}

/// Put back what `set_autonomy_file` found: the record, sealed anew, or
/// none.
pub fn put_back_autonomy(before: Option<String>) {
    let (Ok(store), Ok(sealer)) = (e2e_store(), e2e_sealer()) else {
        return;
    };
    match before {
        Some(text) => store.put_sealed(&StoredAutonomy(text), &sealer),
        None => store.remove::<StoredAutonomy>(),
    };
}
