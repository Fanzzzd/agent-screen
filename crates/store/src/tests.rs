use super::*;
use crate::migration::legacy_files;
use crate::part::{prune_set_aside, quarantine, set_aside_exists};

#[test]
fn markers_match_without_case() {
    let dir = std::env::temp_dir().join(format!("as-store-icase-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("State-Work.sqlite3.corrupt-3.marker"), b"").unwrap();
    assert!(set_aside_exists(&dir.join("state-work.sqlite3")));
    assert!(!set_aside_exists(&dir.join("state-other.sqlite3")));
    std::fs::write(dir.join("State-Work.sqlite3.corrupt-1"), b"").unwrap();
    prune_set_aside(&dir.join("state-work.sqlite3"), 3);
    assert!(!dir.join("State-Work.sqlite3.corrupt-1").exists());
    assert!(dir.join("State-Work.sqlite3.corrupt-3.marker").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn every_legacy_key_is_a_valid_key() {
    let dir = Path::new("/tmp");
    for scope in [Scope::Instance, Scope::Machine] {
        for file in legacy_files(dir, scope, None) {
            assert!(valid_key(file.key), "{}", file.key);
        }
    }
}

#[test]
fn health_reports_the_worst_database() {
    let dump = |a, b| Dump {
        scopes: [a, b]
            .into_iter()
            .map(|health| ScopeDump {
                scope: Scope::Instance,
                path: None,
                health,
                version: None,
                rows: Vec::new(),
            })
            .collect(),
    };
    assert_eq!(dump(Health::Ok, Health::Missing).health(), Health::Ok);
    assert_eq!(
        dump(Health::Volatile, Health::Recovered).health(),
        Health::Volatile
    );
}

#[test]
fn a_failed_set_aside_still_leaves_a_mark_and_the_earlier_copy() {
    let dir = std::env::temp_dir().join(format!("as-store-mark-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("state.sqlite3");
    std::fs::write(&path, b"garbage").unwrap();
    std::fs::write(dir.join("state.sqlite3.corrupt-1"), b"older").unwrap();
    // The copy's name is taken by a folder that isn't empty: the
    // database can't move there and is deleted instead.
    let taken = dir.join("state.sqlite3.corrupt-42");
    std::fs::create_dir_all(taken.join("in")).unwrap();

    assert!(quarantine(&path, 42));
    assert!(!path.exists());
    assert!(dir.join("state.sqlite3.corrupt-42.marker").exists());
    // Nothing earlier goes before the replacement opens.
    assert!(dir.join("state.sqlite3.corrupt-1").exists());
    std::fs::remove_dir_all(&taken).unwrap();
    std::fs::remove_file(dir.join("state.sqlite3.corrupt-1")).unwrap();
    // The marker alone says a database was here.
    assert!(set_aside_exists(&path));

    // Once the replacement works, only this copy's files stay.
    std::fs::write(dir.join("state.sqlite3.corrupt-7"), b"old").unwrap();
    std::fs::write(dir.join("state.sqlite3-wal.corrupt-7"), b"old").unwrap();
    prune_set_aside(&path, 42);
    let mut left: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    left.sort();
    assert_eq!(left, ["state.sqlite3.corrupt-42.marker"]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_instance_named_default_in_any_case_never_takes_the_users_files() {
    let dir = Path::new("/tmp");
    for name in ["default", "Default", "DEFAULT"] {
        let files = legacy_files(dir, Scope::Instance, Some(name));
        assert!(
            files.iter().all(|f| f.key != "autonomy"),
            "{name}: {files:?}"
        );
        assert!(files.iter().any(|f| f.key == "ledger"));
    }
}

/// #489: a held identity whose writes all fail keeps its hold, on a
/// thread of its own, until a later try saves it.
#[test]
fn a_hold_outlives_failed_writes_until_one_saves() {
    use records::Identities;
    use std::time::{Duration, Instant};
    let dir = std::env::temp_dir().join(format!("as-store-holding-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let a: &'static Store = Box::leak(Box::new(Store::open(&dir, None)));
    let b = Store::open(&dir, Some("e2e"));
    assert!(b.put(&Identities::default()));
    let other = rusqlite::Connection::open(dir.join("machine.sqlite3")).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    let hold = a.hold_identity(Duration::ZERO).unwrap();
    a.save_holding(
        hold,
        |Identities(mut all)| {
            all.insert("3".into(), "C".into());
            Some(Identities(all))
        },
        1,
        Duration::from_millis(100),
    );
    // The one try on the store's thread gives up after SQLite's 5 s.
    let started = Instant::now();
    assert!(a.settle(Duration::from_secs(8)));
    assert!(started.elapsed() >= Duration::from_secs(4));
    assert!(b.reclaim_identities(Duration::from_millis(300)).is_none());
    other.execute_batch("ROLLBACK").unwrap();
    let lock = b.reclaim_identities(Duration::from_secs(10));
    assert!(lock.is_some());
    let all = b.get_shared::<Identities>().unwrap().unwrap().0;
    assert_eq!(all.get("3").map(String::as_str), Some("C"));
    drop(lock);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A database in memory isn't every instance's: nothing in it is saved
/// for them, and a shared read of it is refused.
#[test]
fn memory_is_never_shared() {
    use records::Identities;
    let store = Store::open_in_memory();
    assert!(store.put(&Identities::default()));
    assert!(store.get_shared::<Identities>().is_err());
    let mut job = |Identities(all)| Some(Identities(all));
    assert!(!store.try_update(&mut job));
}

/// A record that doesn't decode is never written over with one entry:
/// the hold stays, and quit's wait for holds says so.
#[test]
fn a_garbled_record_keeps_its_hold_and_its_text() {
    use records::Identities;
    use std::time::Duration;
    let dir = std::env::temp_dir().join(format!("as-store-garbled-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let a: &'static Store = Box::leak(Box::new(Store::open(&dir, None)));
    assert!(a.put(&Identities::default()));
    let raw = rusqlite::Connection::open(dir.join("machine.sqlite3")).unwrap();
    raw.execute(
        "UPDATE record SET value = 'not json' WHERE key = 'identities'",
        [],
    )
    .unwrap();
    let hold = a.hold_identity(Duration::ZERO).unwrap();
    a.save_holding(
        hold,
        |Identities(mut all)| {
            all.insert("3".into(), "C".into());
            Some(Identities(all))
        },
        1,
        Duration::from_millis(50),
    );
    assert!(a.settle(Duration::from_secs(5)));
    assert!(!a.settle_holds(Duration::from_millis(200)));
    assert!(a.reclaim_identities(Duration::from_millis(100)).is_none());
    let text: String = raw
        .query_row(
            "SELECT value FROM record WHERE key = 'identities'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(text, "not json");
    assert!(a.get_shared::<Identities>().is_err());
    // Repaired, the retry saves it and the hold goes.
    raw.execute(
        "UPDATE record SET value = '{}' WHERE key = 'identities'",
        [],
    )
    .unwrap();
    assert!(a.settle_holds(Duration::from_secs(5)));
    assert!(a.reclaim_identities(Duration::from_secs(1)).is_some());
    let _ = std::fs::remove_dir_all(&dir);
}
