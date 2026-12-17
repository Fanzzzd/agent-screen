//! The store through its interface: records on both scopes, writes from
//! two handles at once, the legacy import, corruption and newer schemas.

mod common;

use agent_screen_model::autonomy::{Mode, Setting};
use agent_screen_store::records::{DesktopPicture, Identities, PermissionsSeen, Transit};
use agent_screen_store::{Health, Record, Scope, Store, UpdateError};
use common::folder;
use rusqlite::Connection;
use std::path::Path;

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
        Some(Self(text.into()))
    }
    fn encode(&self) -> String {
        self.0.clone()
    }
}

fn increment(store: &Store) -> Result<u64, UpdateError> {
    store.update(|c: Count| (c.0, Some(Count(c.0 + 1))))
}

fn round_trip(store: &Store) {
    assert_eq!(store.get::<Count>(), None);
    assert!(store.put(&Count(3)));
    assert_eq!(store.get::<Count>(), Some(Count(3)));
    let before = increment(store).expect("the increment commits");
    assert_eq!(before, 3);
    assert_eq!(store.get::<Count>(), Some(Count(4)));
    // None writes nothing.
    store
        .update(|_: Count| ((), None))
        .expect("the read commits");
    assert_eq!(store.get::<Count>(), Some(Count(4)));

    assert_eq!(store.get::<Shared>(), None);
    assert!(store.put(&Shared("a".into())));
    store
        .update(|s: Shared| ((), Some(Shared(format!("{}b", s.0)))))
        .expect("the shared update commits");
    assert_eq!(store.get::<Shared>(), Some(Shared("ab".into())));

    assert!(store.put(&Removed(1)));
    assert!(store.remove::<Removed>());
    assert_eq!(store.get::<Removed>(), None);
}

#[derive(Default, Debug, PartialEq)]
struct Removed(u64);

impl Record for Removed {
    const KEY: &'static str = "removed";
    const SCOPE: Scope = Scope::Instance;
    fn decode(text: &str) -> Option<Self> {
        text.parse().ok().map(Removed)
    }
    fn encode(&self) -> String {
        self.0.to_string()
    }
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
}

#[test]
fn databases_are_private_to_the_user() {
    use std::os::unix::fs::PermissionsExt;
    let dir = folder("private");
    let store = Store::open(&dir, None);
    assert!(store.put(&Count(1)));
    assert!(store.put(&Shared("x".into())));
    for name in ["state.sqlite3", "machine.sqlite3"] {
        let mode = fs_err::metadata(dir.join(name))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "{name}");
    }
}

#[test]
fn a_failed_commit_does_not_return_the_job_result() {
    let dir = folder("commit-error");
    let store = Store::open(&dir, None);
    assert!(store.put(&Count(7)));
    // The UPDATE succeeds. Only COMMIT checks the missing parent.
    let conn = Connection::open(dir.join("state.sqlite3")).unwrap();
    conn.execute_batch(
        "CREATE TABLE parent(id INTEGER PRIMARY KEY);
         CREATE TABLE child(id INTEGER REFERENCES parent DEFERRABLE INITIALLY DEFERRED);
         CREATE TRIGGER reject_eight AFTER UPDATE ON record WHEN NEW.value = '8'
         BEGIN INSERT INTO child VALUES(1); END;",
    )
    .unwrap();
    let result = increment(&store);
    assert_eq!(store.get::<Count>(), Some(Count(7)));
    assert!(matches!(result, Err(UpdateError::Transaction(_))));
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
                    increment(store).unwrap();
                }
            });
        }
    });
    assert_eq!(a.get::<Count>(), Some(Count(400)));
    assert_eq!(
        Store::open(&dir, Some("t")).get::<Count>(),
        Some(Count(400))
    );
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
        fs_err::write(dir.join(name), text).expect("the legacy file is written");
    }
}

/// The rows of a scope, by key, from a read-only dump.
fn rows(store: &Store, scope: Scope) -> Vec<(String, String)> {
    store
        .dump()
        .scopes
        .into_iter()
        .find(|s| s.scope == scope)
        .expect("the dump lists every scope")
        .rows
        .into_iter()
        .map(|r| (r.key, r.value))
        .collect()
}

/// The rows `legacy` imports as they are: all but the stamped ledger.
fn expected(instance: Option<&str>, scope: Scope) -> Vec<(String, String)> {
    let mut rows: Vec<(String, String)> = legacy(instance)
        .into_iter()
        .filter(|(key, s, _, _)| *s == scope && *key != "ledger")
        .map(|(key, _, _, text)| (key.to_string(), text.to_string()))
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
        assert_eq!(
            store.get::<DesktopPicture>(),
            Some(DesktopPicture("indigo".into()))
        );
        for scope in [Scope::Instance, Scope::Machine] {
            let mut got = rows(&store, scope);
            let ledger = got.iter().position(|(k, _)| k == "ledger");
            if let Some(i) = ledger {
                // The bare list keeps the file's time, as the ledger's
                // pre-boot cutoff reads it.
                let value: serde_json::Value = serde_json::from_str(&got.remove(i).1).unwrap();
                assert_eq!(value["displays"], serde_json::json!([]));
                assert!(value["savedMs"].as_u64().unwrap() > 0, "{value}");
            }
            assert_eq!(ledger.is_some(), scope == Scope::Instance);
            assert_eq!(got, expected(instance, scope), "{scope:?}");
        }
        // The files stay, for a downgrade.
        for (_, _, name, _) in legacy(instance) {
            assert!(dir.join(&name).exists(), "{name}");
        }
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

    fs_err::write(dir.join("transit-t.json"), r#"{"on":true}"#).unwrap();
    fs_err::write(dir.join("desktop-picture-t.txt"), "sky").unwrap();
    fs_err::write(dir.join("identities.json"), r#"{"1":"NEW"}"#).unwrap();
    let again = Store::open(&dir, Some("t"));
    assert_eq!(again.get::<Transit>(), Some(Transit { on: false }));
    assert_eq!(
        again.get::<DesktopPicture>(),
        Some(DesktopPicture("indigo".into()))
    );
    assert_eq!(again.get::<Identities>().unwrap().0.get("1"), None);
}

#[test]
fn a_corrupt_database_is_set_aside_and_imported_again() {
    let dir = folder("corrupt");
    write_legacy(&dir, Some("t"));
    let path = dir.join("state-t.sqlite3");
    fs_err::write(&path, b"this is not a database, not at all, no header here").unwrap();
    // An earlier copy set aside: only the newest stays.
    fs_err::write(dir.join("state-t.sqlite3.corrupt-1"), b"old").unwrap();

    let store = Store::open(&dir, Some("t"));
    assert_eq!(store.get::<Transit>(), Some(Transit { on: true }));
    let dump = store.dump();
    assert_eq!(dump.scopes[0].health, Health::Recovered);
    // The machine's database wasn't opened, nor made.
    assert_eq!(dump.scopes[1].health, Health::Missing);
    assert_eq!(dump.health(), Health::Recovered);
    let set_aside: Vec<String> = fs_err::read_dir(&*dir)
        .unwrap()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.starts_with("state-t.sqlite3.corrupt-"))
        .collect();
    assert_eq!(set_aside.len(), 1, "{set_aside:?}");
    assert_ne!(set_aside[0], "state-t.sqlite3.corrupt-1");
    assert_eq!(
        fs_err::read(dir.join(&set_aside[0])).unwrap(),
        b"this is not a database, not at all, no header here"
    );
    assert!(store.put(&Transit { on: false }));
    assert_eq!(
        Store::open(&dir, Some("t")).get::<Transit>(),
        Some(Transit { on: false })
    );
}

#[test]
fn a_database_it_cannot_make_lives_in_memory() {
    let dir = folder("volatile");
    write_legacy(&dir, Some("t"));
    // A folder where the database would go: SQLite can open neither it
    // nor a new file there.
    fs_err::create_dir_all(dir.join("state-t.sqlite3")).unwrap();
    let store = Store::open(&dir, Some("t"));
    assert_eq!(store.get::<Transit>(), Some(Transit { on: true }));
    assert!(!store.put(&Transit { on: false }));
    assert_eq!(store.get::<Transit>(), Some(Transit { on: false }));
    assert_eq!(store.dump().health(), Health::Volatile);
    // Something is where the database goes: never a grant from a file
    // beside it.
    assert_eq!(store.get::<Setting>(), None);
    // The folder was left alone.
    assert!(dir.join("state-t.sqlite3").is_dir());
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
    increment(&store).unwrap();
    assert_eq!(store.get::<Count>(), Some(Count(8)));
    let dump = store.dump();
    assert_eq!(dump.scopes[0].version, Some(99));
    assert_eq!(dump.scopes[0].health, Health::Ok);
}

#[test]
fn a_row_no_record_reads_any_more_leaves_the_store_healthy() {
    // An earlier version's `spaces-noticed`, and its legacy file, stay on
    // an upgraded Mac: nothing reads them and nothing breaks.
    let dir = folder("retired");
    fs_err::write(dir.join("spaces-noticed-t"), "").unwrap();
    {
        let store = Store::open(&dir, Some("t"));
        assert!(store.put(&Count(1)));
    }
    {
        let conn = Connection::open(dir.join("state-t.sqlite3")).unwrap();
        conn.execute(
            "INSERT INTO record (key, value, updated_ms) VALUES ('spaces-noticed', '{}', 1)",
            [],
        )
        .unwrap();
    }
    let store = Store::open(&dir, Some("t"));
    assert_eq!(store.get::<Count>(), Some(Count(1)));
    increment(&store).unwrap();
    assert_eq!(store.get::<Count>(), Some(Count(2)));
    let dump = store.dump();
    assert_eq!(dump.scopes[0].health, Health::Ok);
    assert!(
        rows(&store, Scope::Instance)
            .iter()
            .any(|(k, _)| k == "spaces-noticed")
    );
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
}

#[test]
fn a_state_folder_that_is_a_file_lives_in_memory() {
    let dir = folder("unusable");
    // The state folder is a file: nothing can be made in it.
    let file = dir.join("not-a-folder");
    fs_err::write(&file, "x").unwrap();
    let store = Store::open(&file, Some("t"));
    assert_eq!(store.get::<Count>(), None);
    // In memory for this launch: writes land there, not saved.
    assert!(!store.put(&Count(2)));
    assert_eq!(store.update(|c: Count| (c.0, None)).unwrap(), 2);
    assert!(matches!(increment(&store), Err(UpdateError::Volatile)));
    assert_eq!(store.get::<Count>(), Some(Count(3)));
    assert_eq!(store.dump().health(), Health::Volatile);
}

#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "an update job used the store")]
fn an_update_job_must_not_use_the_store() {
    let store = Store::open_in_memory();
    store
        .update(|_: Count| (store.get::<Shared>(), None))
        .unwrap();
}

/// The Autonomy Mode an earlier version left in `autonomy-<i>.json`:
/// Auto, with every block off.
const GRANTING: &str = r#"{"mode":"auto","protected":[],"yoloEnded":null,"allowUserDisplays":true,"unrestricted":true}"#;

#[test]
fn a_revoked_autonomy_mode_is_not_brought_back_after_corruption() {
    let dir = folder("revoked");
    fs_err::write(dir.join("autonomy-t.json"), GRANTING).unwrap();
    fs_err::write(dir.join("transit-t.json"), r#"{"on":true}"#).unwrap();
    // The first database imports it.
    let store = Store::open(&dir, Some("t"));
    let first = store.get::<Setting>().unwrap();
    assert_eq!(first.mode(), Mode::Auto);
    assert!(first.unrestricted && first.user_displays);
    // The user revokes all of it.
    let mut revoked = first;
    revoked.stop();
    revoked.set_unrestricted(false);
    revoked.set_user_displays(false);
    assert!(store.put(&revoked));
    drop(store);

    // The database is damaged; the stale file is still there.
    fs_err::write(
        dir.join("state-t.sqlite3"),
        b"garbage, not a database at all, no",
    )
    .unwrap();
    fs_err::remove_file(dir.join("state-t.sqlite3-wal")).ok();
    let store = Store::open(&dir, Some("t"));
    assert_eq!(store.get::<Transit>(), Some(Transit { on: true }));
    assert_eq!(store.dump().scopes[0].health, Health::Recovered);
    // No record: the app reads the default, which fails closed.
    assert_eq!(store.get::<Setting>(), None);
    let closed = Setting::default();
    assert_eq!(closed.mode(), Mode::Ask);
    assert!(!closed.unrestricted && !closed.user_displays);
    drop(store);

    // Nor on the next launch: the set-aside copy says a database was here.
    let again = Store::open(&dir, Some("t"));
    assert_eq!(again.get::<Setting>(), None);
}

#[test]
fn a_database_made_again_while_open_elsewhere_is_never_rebuilt_twice() {
    const HANDLES: usize = 8;
    let dir = folder("recover-race");
    fs_err::write(dir.join("autonomy-t.json"), GRANTING).unwrap();
    let path = dir.join("state-t.sqlite3");
    let garbage = b"garbage, not a database at all, not one bit of it";
    fs_err::write(&path, garbage).unwrap();

    let barrier = std::sync::Barrier::new(HANDLES);
    std::thread::scope(|s| {
        for _ in 0..HANDLES {
            s.spawn(|| {
                let store = Store::open(&dir, Some("t"));
                barrier.wait();
                increment(&store).unwrap();
                assert_ne!(store.dump().scopes[0].health, Health::Volatile);
            });
        }
    });
    // Every handle wrote to the one database made anew: none was set
    // aside after another handle used it.
    let store = Store::open(&dir, Some("t"));
    assert_eq!(store.get::<Count>(), Some(Count(HANDLES as u64)));
    assert_eq!(store.get::<Setting>(), None);
    let set_aside: Vec<String> = fs_err::read_dir(&*dir)
        .unwrap()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.contains(".corrupt-"))
        .collect();
    assert_eq!(set_aside.len(), 1, "{set_aside:?}");
    assert_eq!(fs_err::read(dir.join(&set_aside[0])).unwrap(), garbage);
}

#[test]
fn the_users_app_and_an_instance_named_default_never_share_a_database() {
    let dir = folder("default-name");
    fs_err::write(dir.join("transit-default.json"), r#"{"on":true}"#).unwrap();
    fs_err::write(dir.join("autonomy-default.json"), GRANTING).unwrap();
    fs_err::write(dir.join("ledger.json"), "[]").unwrap();
    fs_err::write(
        dir.join("ledger-default.json"),
        r#"{"savedMs":1,"displays":[]}"#,
    )
    .unwrap();

    let user = Store::open(&dir, None);
    let named = Store::open(&dir, Some("default"));
    assert!(user.put(&Count(1)));
    assert_eq!(named.get::<Count>(), None);
    assert!(named.put(&Count(2)));
    assert_eq!(user.get::<Count>(), Some(Count(1)));
    assert!(dir.join("state.sqlite3").exists());
    assert!(dir.join("state-default.sqlite3").exists());

    // `<stem>-default.json` was the user's app's; `ledger-default.json`
    // the named instance's alone.
    assert_eq!(user.get::<Transit>(), Some(Transit { on: true }));
    assert_eq!(user.get::<Setting>().unwrap().mode(), Mode::Auto);
    assert_eq!(named.get::<Transit>(), None);
    assert_eq!(named.get::<Setting>(), None);
    let ledger = |store: &Store| {
        rows(store, Scope::Instance)
            .into_iter()
            .find(|(k, _)| k == "ledger")
            .map(|(_, v)| v)
    };
    assert_eq!(
        ledger(&named).as_deref(),
        Some(r#"{"savedMs":1,"displays":[]}"#)
    );
    assert!(ledger(&user).unwrap().contains("\"displays\":[]"));
}

#[test]
fn an_existing_readable_database_is_made_private_on_open() {
    use std::os::unix::fs::PermissionsExt;
    let dir = folder("tighten");
    let store = Store::open(&dir, None);
    assert!(store.put(&Count(1)));
    drop(store);
    let path = dir.join("state.sqlite3");
    for name in ["state.sqlite3", "state.sqlite3-wal", "state.sqlite3-shm"] {
        let file = dir.join(name);
        if file.exists() {
            fs_err::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
    }
    let store = Store::open(&dir, None);
    assert_eq!(store.get::<Count>(), Some(Count(1)));
    for name in ["state.sqlite3", "state.sqlite3-wal", "state.sqlite3-shm"] {
        let file = dir.join(name);
        if file.exists() {
            let mode = fs_err::metadata(&file).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "{name}");
        }
    }
    assert!(path.exists());

    // A state folder that isn't there is made the user's alone.
    let nested = dir.join("made/here");
    assert!(Store::open(&nested, None).put(&Count(1)));
    for folder in [dir.join("made"), nested] {
        let mode = fs_err::metadata(&folder).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700, "{}", folder.display());
    }
}

#[test]
fn a_read_never_waits_behind_a_write_waiting_for_another_process() {
    let dir = folder("read-beside-write");
    let store = Store::open(&dir, None);
    assert!(store.put(&Count(1)));
    // Another process holds the write lock.
    let other = Connection::open(dir.join("state.sqlite3")).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    std::thread::scope(|s| {
        // This handle's write waits for it, holding the writer.
        let writer = s.spawn(|| store.put(&Count(2)));
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(!writer.is_finished());
        let started = std::time::Instant::now();
        assert_eq!(store.get::<Count>(), Some(Count(1)));
        assert!(
            started.elapsed() < std::time::Duration::from_millis(500),
            "{:?}",
            started.elapsed()
        );
        other.execute_batch("ROLLBACK").unwrap();
        assert!(writer.join().unwrap());
    });
    assert_eq!(store.get::<Count>(), Some(Count(2)));
}

#[test]
fn an_instance_named_default_in_another_case_never_imports_the_users_grant() {
    let dir = folder("default-case");
    fs_err::write(dir.join("autonomy-default.json"), GRANTING).unwrap();
    fs_err::write(dir.join("transit-default.json"), r#"{"on":true}"#).unwrap();
    let named = Store::open(&dir, Some("Default"));
    assert_eq!(named.get::<Setting>(), None);
    assert_eq!(named.get::<Transit>(), None);
    assert_eq!(
        Store::open(&dir, None).get::<Setting>().unwrap().mode(),
        Mode::Auto
    );
}

/// A file that fell back to memory keeps the write for this launch, yet
/// says it isn't saved, so the caller saves it again.
#[test]
fn volatile_put_is_not_durable() {
    let dir = folder("volatile-put");
    // A folder where the database goes: SQLite can't open it.
    fs_err::create_dir(dir.join("state.sqlite3")).unwrap();
    let store = Store::open(&dir, None);
    assert!(!store.put(&Count(5)));
    assert_eq!(store.get::<Count>(), Some(Count(5)));
    assert!(Store::open_in_memory().put(&Count(5)));
}

#[test]
fn permissions_seen_round_trips() {
    let seen = PermissionsSeen {
        screen: true,
        accessibility: false,
    };
    let store = Store::open_in_memory();
    assert!(store.put(&seen));
    pretty_assertions::assert_eq!(store.get::<PermissionsSeen>(), Some(seen));
    pretty_assertions::assert_eq!(
        PermissionsSeen::decode("{}"),
        Some(PermissionsSeen::default())
    );
    assert_eq!(PermissionsSeen::decode("not json"), None);
}

#[test]
fn state_dump_json_shape_matches_snapshot() {
    let store = Store::open_in_memory();
    assert!(store.put(&Count(2)));
    assert!(store.put(&PermissionsSeen {
        screen: true,
        accessibility: false,
    }));
    let mut dump = store.dump().to_json();
    for scope in dump["scopes"].as_array_mut().unwrap() {
        for row in scope["rows"].as_array_mut().unwrap() {
            assert!(row["updatedMs"].as_i64().unwrap() > 0);
            row["updatedMs"] = serde_json::json!(0);
        }
    }
    insta::with_settings!({ sort_maps => true }, {
        insta::assert_json_snapshot!(dump, @r###"
        {
          "health": "ok",
          "scopes": [
            {
              "health": "ok",
              "path": null,
              "rows": [
                {
                  "key": "count",
                  "sealed": false,
                  "updatedMs": 0,
                  "value": 2
                },
                {
                  "key": "permissions-seen",
                  "sealed": false,
                  "updatedMs": 0,
                  "value": {
                    "accessibility": false,
                    "screen": true
                  }
                }
              ],
              "scope": "instance",
              "version": 1
            },
            {
              "health": "missing",
              "path": null,
              "rows": [],
              "scope": "machine",
              "version": null
            }
          ]
        }
        "###);
    });
}

#[test]
fn unreadable_recovery_lock_forces_volatile_without_creating_disk_database() {
    let dir = tempfile::tempdir().unwrap();
    fs_err::create_dir_all(dir.path().join("state.sqlite3.recover.lock")).unwrap();
    let store = Store::open(dir.path(), None);
    assert!(!store.put(&Count(5)));
    assert_eq!(store.dump().health(), Health::Volatile);
    assert!(!dir.path().join("state.sqlite3").exists());
}

#[test]
fn exclusive_recovery_lock_keeps_unopened_dump_unreadable() {
    let dir = tempfile::tempdir().unwrap();
    assert!(Store::open(dir.path(), None).put(&Count(9)));
    let lock = fs_err::File::open(dir.path().join("state.sqlite3.recover.lock")).unwrap();
    lock.try_lock().unwrap();
    let dump = Store::open(dir.path(), None).dump();
    assert_eq!(dump.health(), Health::Unreadable);
    assert!(dump.scopes[0].rows.is_empty());
}
