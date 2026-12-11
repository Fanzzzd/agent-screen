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
