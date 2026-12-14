//! App Notes in the store (ADR 0037): a plain, unsealed record of the
//! instance's database that survives a reopen and stays out of other
//! instances.

use agent_screen_model::app_notes::{AppNotes, Source};
use agent_screen_store::{Record, Scope, Store};
use std::path::PathBuf;

fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("as-app-notes-{name}-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).expect("the scratch folder is created under the temp dir");
    dir
}

#[test]
fn app_notes_round_trip_unsealed_per_instance() {
    assert_eq!(<AppNotes as Record>::KEY, "app-notes");
    assert_eq!(<AppNotes as Record>::SCOPE, Scope::Instance);
    let dir = folder("round-trip");
    let store = Store::open(&dir, Some("t"));
    assert_eq!(store.get::<AppNotes>(), None);
    let changed = store.update(|mut notes: AppNotes| {
        let note = notes.set("com.apple.Safari", "Cmd+L focuses the address bar.");
        let deleted = notes.delete("com.tencent.xinWeChat");
        ((note.is_ok(), deleted), Some(notes))
    });
    assert_eq!(changed, (true, true));

    // The next launch reads the same notes.
    let again = Store::open(&dir, Some("t"));
    let notes = again.get::<AppNotes>().unwrap();
    let safari = notes.get("com.apple.Safari").unwrap();
    assert_eq!(safari.text, "Cmd+L focuses the address bar.");
    assert_eq!(safari.source, Source::Learned);
    assert_eq!(notes.get("com.tencent.xinWeChat"), None);
    assert_eq!(
        notes.get("com.tencent.WeWorkMac").unwrap().source,
        Source::BuiltIn
    );

    // Plain text in the row, no seal.
    let row = again
        .dump()
        .scopes
        .into_iter()
        .find(|s| s.scope == Scope::Instance)
        .unwrap()
        .rows
        .into_iter()
        .find(|r| r.key == "app-notes")
        .unwrap();
    assert!(!row.sealed);
    assert!(row.value.contains("com.apple.Safari"));

    // Another instance, as the e2e one, has its own.
    assert_eq!(Store::open(&dir, Some("e2e")).get::<AppNotes>(), None);
    std::fs::remove_dir_all(&dir).ok();
}
