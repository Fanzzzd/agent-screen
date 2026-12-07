//! The store through its interface: records on both scopes, writes from
//! two handles at once, the legacy import, corruption and newer schemas.

use agent_screen_store::records::{DesktopPicture, Identities, SpacesNoticed, Transit};
use agent_screen_store::{Health, Record, Scope, Store};
use rusqlite::Connection;
use std::path::{Path, PathBuf};

/// A fresh, empty folder for one test.
fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("as-store-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[derive(Default, Debug, PartialEq)]
struct Count(u64);

impl Record for Count {
    const KEY: &'static str = "count";
    const SCOPE: Scope = Scope::Instance;
    fn decode(text: &str) -> Option<Self> {
        text.parse().ok().map(Count)
    }
    fn encode(&self) -> String {
        self.0.to_string()
    }
}

#[derive(Default, Debug, PartialEq)]
struct Shared(String);

impl Record for Shared {
    const KEY: &'static str = "shared";
    const SCOPE: Scope = Scope::Machine;
    fn decode(text: &str) -> Option<Self> {
        Some(Shared(text.into()))
    }
    fn encode(&self) -> String {
        self.0.clone()
    }
}

fn round_trip(store: &Store) {
    assert_eq!(store.get::<Count>(), None);
    assert!(store.put(&Count(3)));
    assert_eq!(store.get::<Count>(), Some(Count(3)));
    let before = store.update(|c: Count| (c.0, Some(Count(c.0 + 1))));
    assert_eq!(before, 3);
    assert_eq!(store.get::<Count>(), Some(Count(4)));
    // None writes nothing.
    store.update(|_: Count| ((), None));
    assert_eq!(store.get::<Count>(), Some(Count(4)));

    assert_eq!(store.get::<Shared>(), None);
    assert!(store.put(&Shared("a".into())));
    store.update(|s: Shared| ((), Some(Shared(format!("{}b", s.0)))));
    assert_eq!(store.get::<Shared>(), Some(Shared("ab".into())));
}

#[test]
fn records_round_trip_on_both_scopes() {
    round_trip(&Store::open_in_memory());
    let dir = folder("round-trip");
    round_trip(&Store::open(&dir, Some("t")));
    // Another handle, as the next launch, reads what the first wrote.
    let again = Store::open(&dir, Some("t"));
    assert_eq!(again.get::<Count>(), Some(Count(4)));
    assert_eq!(again.get::<Shared>(), Some(Shared("ab".into())));
    // Instances keep their own records and share the machine's.
    let other = Store::open(&dir, Some("u"));
    assert_eq!(other.get::<Count>(), None);
    assert_eq!(other.get::<Shared>(), Some(Shared("ab".into())));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn databases_are_private_to_the_user() {
    use std::os::unix::fs::PermissionsExt;
    let dir = folder("private");
    let store = Store::open(&dir, None);
    assert!(store.put(&Count(1)));
    assert!(store.put(&Shared("x".into())));
    for name in ["state-default.sqlite3", "machine.sqlite3"] {
        let mode = std::fs::metadata(dir.join(name))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "{name}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn two_handles_never_lose_an_update() {
    let dir = folder("concurrent");
    let a = Store::open(&dir, Some("t"));
    let b = Store::open(&dir, Some("t"));
    std::thread::scope(|s| {
        for store in [&a, &b] {
            s.spawn(move || {
                for _ in 0..200 {
                    store.update(|c: Count| ((), Some(Count(c.0 + 1))));
                }
            });
        }
    });
    assert_eq!(a.get::<Count>(), Some(Count(400)));
    assert_eq!(
        Store::open(&dir, Some("t")).get::<Count>(),
        Some(Count(400))
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Every file earlier versions kept, for `instance`, with the text each
/// held, by key.
fn legacy(instance: Option<&str>) -> Vec<(&'static str, Scope, String, &'static str)> {
    let named = instance.unwrap_or("default");
    let bare = |stem: &str| match instance {
        Some(i) => format!("{stem}-{i}.json"),
        None => format!("{stem}.json"),
    };
    vec![
        (
            "autonomy",
            Scope::Instance,
            format!("autonomy-{named}.json"),
            r#"{"mode":"auto","protected":[],"yoloEnded":null}"#,
        ),
        (
            "transit",
            Scope::Instance,
            format!("transit-{named}.json"),
            r#"{"on":true}"#,
        ),
        (
            "reports",
            Scope::Instance,
            format!("reports-{named}.json"),
            r#"{"automatic":false}"#,
        ),
        (
            "update-channel",
            Scope::Instance,
            format!("update-channel-{named}.json"),
            r#"{"channel":"nightly"}"#,
        ),
        (
            "update-told",
            Scope::Instance,
            format!("update-{named}.json"),
            r#"{"told":"0.1.40"}"#,
        ),
        (
            "dismissed-phones",
            Scope::Instance,
            format!("dismissed-phones-{named}.json"),
            r#"["usb:1"]"#,
        ),
        (
            "spaces-noticed",
            Scope::Instance,
            format!("spaces-noticed-{named}"),
            "",
        ),
        (
            "desktop-picture",
            Scope::Instance,
            format!("desktop-picture-{named}.txt"),
            "indigo",
        ),
        (
            "serials",
            Scope::Instance,
            bare("serials"),
            r#"{"sizes":[]}"#,
        ),
        (
            "bad-units",
            Scope::Instance,
            bare("bad-units"),
            r#"{"units":[]}"#,
        ),
        (
            "mirrors",
            Scope::Instance,
            bare("mirrors"),
            r#"{"landed":[]}"#,
        ),
        ("ledger", Scope::Instance, bare("ledger"), "[]"),
        (
            "arrangements",
            Scope::Machine,
            "arrangements.json".into(),
            r#"{"sets":[]}"#,
        ),
        (
            "identities",
            Scope::Machine,
            "identities.json".into(),
            r#"{"10001":"ABC"}"#,
        ),
    ]
}

fn write_legacy(dir: &Path, instance: Option<&str>) {
    for (_, _, name, text) in legacy(instance) {
        std::fs::write(dir.join(name), text).unwrap();
    }
}

/// The rows of a scope, by key, from a read-only dump.
fn rows(store: &Store, scope: Scope) -> Vec<(String, String)> {
    store
        .dump()
        .scopes
        .into_iter()
        .find(|s| s.scope == scope)
        .unwrap()
        .rows
        .into_iter()
        .map(|r| (r.key, r.value))
        .collect()
}

fn expected(instance: Option<&str>, scope: Scope) -> Vec<(String, String)> {
    let mut rows: Vec<(String, String)> = legacy(instance)
        .into_iter()
        .filter(|(_, s, _, _)| *s == scope)
        .map(|(key, _, _, text)| {
            let text = if key == "spaces-noticed" { "{}" } else { text };
            (key.to_string(), text.to_string())
        })
        .collect();
    rows.sort();
    rows
}

#[test]
fn every_legacy_file_is_imported_verbatim() {
    for instance in [Some("e2e"), None] {
        let dir = folder(&format!("legacy-{}", instance.unwrap_or("default")));
        write_legacy(&dir, instance);
        let store = Store::open(&dir, instance);
        // Opening a database imports, so ask for one record of each scope.
        assert_eq!(store.get::<Transit>(), Some(Transit { on: true }));
        assert_eq!(
            store.get::<Identities>().unwrap().0.get("10001"),
            Some(&"ABC".to_string())
        );
        assert_eq!(store.get::<SpacesNoticed>(), Some(SpacesNoticed));
        assert_eq!(
            store.get::<DesktopPicture>(),
            Some(DesktopPicture("indigo".into()))
        );
        for scope in [Scope::Instance, Scope::Machine] {
            assert_eq!(rows(&store, scope), expected(instance, scope), "{scope:?}");
        }
        // The files stay, for a downgrade.
        for (_, _, name, _) in legacy(instance) {
            assert!(dir.join(&name).exists(), "{name}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn another_instances_legacy_files_are_not_imported() {
    let dir = folder("legacy-other");
    write_legacy(&dir, Some("e2e"));
    let store = Store::open(&dir, None);
    assert_eq!(store.get::<Transit>(), None);
    assert!(store.get::<Identities>().is_some());
    assert!(rows(&store, Scope::Instance).is_empty());
    // The machine's are everyone's.
    assert_eq!(rows(&store, Scope::Machine), expected(None, Scope::Machine));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn legacy_files_are_imported_once_and_never_read_again() {
    let dir = folder("legacy-once");
    write_legacy(&dir, Some("t"));
    let store = Store::open(&dir, Some("t"));
    assert_eq!(store.get::<Transit>(), Some(Transit { on: true }));
    assert!(store.get::<Identities>().is_some());
    assert!(store.put(&Transit { on: false }));
    drop(store);

    std::fs::write(dir.join("transit-t.json"), r#"{"on":true}"#).unwrap();
    std::fs::write(dir.join("desktop-picture-t.txt"), "sky").unwrap();
    std::fs::write(dir.join("identities.json"), r#"{"1":"NEW"}"#).unwrap();
    let again = Store::open(&dir, Some("t"));
    assert_eq!(again.get::<Transit>(), Some(Transit { on: false }));
    assert_eq!(
        again.get::<DesktopPicture>(),
        Some(DesktopPicture("indigo".into()))
    );
    assert_eq!(again.get::<Identities>().unwrap().0.get("1"), None);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_corrupt_database_is_set_aside_and_imported_again() {
    let dir = folder("corrupt");
    write_legacy(&dir, Some("t"));
    let path = dir.join("state-t.sqlite3");
    std::fs::write(&path, b"this is not a database, not at all, no header here").unwrap();
    // An earlier copy set aside: only the newest stays.
    std::fs::write(dir.join("state-t.sqlite3.corrupt-1"), b"old").unwrap();

    let store = Store::open(&dir, Some("t"));
    assert_eq!(store.get::<Transit>(), Some(Transit { on: true }));
    let dump = store.dump();
    assert_eq!(dump.scopes[0].health, Health::Recovered);
    // The machine's database wasn't opened, nor made.
    assert_eq!(dump.scopes[1].health, Health::Missing);
    assert_eq!(dump.health(), Health::Recovered);
    let set_aside: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.starts_with("state-t.sqlite3.corrupt-"))
        .collect();
    assert_eq!(set_aside.len(), 1, "{set_aside:?}");
    assert_ne!(set_aside[0], "state-t.sqlite3.corrupt-1");
    assert_eq!(
        std::fs::read(dir.join(&set_aside[0])).unwrap(),
        b"this is not a database, not at all, no header here"
    );
    assert!(store.put(&Transit { on: false }));
    assert_eq!(
        Store::open(&dir, Some("t")).get::<Transit>(),
        Some(Transit { on: false })
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_database_it_cannot_make_lives_in_memory() {
    let dir = folder("volatile");
    write_legacy(&dir, Some("t"));
    // A folder where the database would go: SQLite can open neither it
    // nor a new file there.
    std::fs::create_dir_all(dir.join("state-t.sqlite3")).unwrap();
    let store = Store::open(&dir, Some("t"));
    assert_eq!(store.get::<Transit>(), Some(Transit { on: true }));
    assert!(store.put(&Transit { on: false }));
    assert_eq!(store.get::<Transit>(), Some(Transit { on: false }));
    assert_eq!(store.dump().health(), Health::Volatile);
    // The folder was left alone.
    assert!(dir.join("state-t.sqlite3").is_dir());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_newer_schema_is_used_as_it_is() {
    let dir = folder("newer");
    write_legacy(&dir, Some("t"));
    {
        let conn = Connection::open(dir.join("state-t.sqlite3")).unwrap();
        conn.execute_batch(
            "CREATE TABLE record (key TEXT PRIMARY KEY, value TEXT NOT NULL, seal BLOB,
                updated_ms INTEGER NOT NULL, later TEXT) WITHOUT ROWID;
             INSERT INTO record (key, value, updated_ms) VALUES ('count', '7', 1);
             PRAGMA user_version = 99;",
        )
        .unwrap();
    }
    let store = Store::open(&dir, Some("t"));
    assert_eq!(store.get::<Count>(), Some(Count(7)));
    // No import into a database a newer version made.
    assert_eq!(store.get::<Transit>(), None);
    store.update(|c: Count| ((), Some(Count(c.0 + 1))));
    assert_eq!(store.get::<Count>(), Some(Count(8)));
    let dump = store.dump();
    assert_eq!(dump.scopes[0].version, Some(99));
    assert_eq!(dump.scopes[0].health, Health::Ok);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn dump_never_makes_a_database() {
    let dir = folder("dump");
    write_legacy(&dir, Some("t"));
    let dump = Store::open(&dir, Some("t")).dump();
    assert!(dump.scopes.iter().all(|s| s.health == Health::Missing));
    assert!(!dir.join("state-t.sqlite3").exists());
    assert!(!dir.join("machine.sqlite3").exists());

    let store = Store::open(&dir, Some("t"));
    assert!(store.put(&Count(5)));
    drop(store);
    let dump = Store::open(&dir, Some("t")).dump();
    assert_eq!(dump.scopes[0].health, Health::Ok);
    assert_eq!(dump.scopes[0].version, Some(1));
    assert!(
        dump.scopes[0]
            .rows
            .iter()
            .any(|r| r.key == "count" && r.value == "5")
    );
    let json = dump.to_json();
    assert_eq!(json["scopes"][0]["scope"], "instance");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_state_folder_that_is_a_file_lives_in_memory() {
    let dir = folder("unusable");
    // The state folder is a file: nothing can be made in it.
    let file = dir.join("not-a-folder");
    std::fs::write(&file, "x").unwrap();
    let store = Store::open(&file, Some("t"));
    assert_eq!(store.get::<Count>(), None);
    // In memory for this launch: writes land there.
    assert!(store.put(&Count(2)));
    assert_eq!(store.update(|c: Count| (c.0, None)), 2);
    assert_eq!(store.dump().health(), Health::Volatile);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "an update job used the store")]
fn an_update_job_must_not_use_the_store() {
    let store = Store::open_in_memory();
    store.update(|_: Count| (store.get::<Shared>(), None));
}
