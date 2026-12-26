use super::*;
use crate::migration::legacy_files;
use crate::part::{prune_set_aside, quarantine, set_aside_exists};

#[test]
fn app_notes_publish_successful_edits_only_in_their_instance() {
    let dir = tempfile::tempdir().unwrap();
    let open = || Store::open(dir.path(), Some("e2e"));
    let store = open();
    let app = "test.editor";
    assert!(store.app_note(app).is_none());
    let save = || store.write_app_note(app, "Use Tab", false).unwrap().1;
    assert!(save());
    assert!(!save());
    assert!(!store.write_app_note(app, "Use Tab", true).unwrap().1);
    assert!(
        store
            .change_app_notes(|notes| {
                notes.delete(app);
                notes.set(app, "")
            })
            .is_err()
    );
    assert_eq!(store.app_notes_revision(), 1);
    assert_eq!(store.app_note(app).unwrap().text, "Use Tab");
    assert_eq!(open().app_notes(), store.app_notes());
    assert!(Store::open(dir.path(), None).app_note(app).is_none());
    assert_eq!(store.remove_app_note(app, false), Ok((true, None)));
    assert!(open().app_note(app).is_none());
}

#[test]
fn a_failed_first_read_never_replaces_the_saved_app_notes() {
    use agent_screen_model::{app_notes::NoteError, display_drag::Layouts};

    let dir = tempfile::tempdir().unwrap();
    let open = || Store::open(dir.path(), Some("e2e"));
    let saved = open();
    saved.write_app_note("test.one", "Use Tab", false).unwrap();
    saved
        .write_app_note("test.two", "Use Return", false)
        .unwrap();
    drop(saved);

    let store = open();
    assert!(store.get::<Layouts>().is_none());
    let other = rusqlite::Connection::open(dir.path().join("state-e2e.sqlite3")).unwrap();
    other
        .execute_batch("ALTER TABLE record RENAME TO away")
        .unwrap();
    assert!(store.app_note("test.one").is_none());
    assert_eq!(
        store.write_app_note("test.three", "Use Esc", false),
        Err(NoteError::Unreadable)
    );
    assert_eq!(store.remove_app_note("test.one", false), Err(Unreadable));
    other
        .execute_batch("ALTER TABLE away RENAME TO record")
        .unwrap();

    store
        .write_app_note("test.three", "Use Esc", false)
        .unwrap();
    let after = open();
    assert_eq!(after.app_note("test.one").unwrap().text, "Use Tab");
    assert_eq!(after.app_note("test.two").unwrap().text, "Use Return");
}

#[test]
fn display_layouts_survive_restart_only_in_their_own_instance() {
    use agent_screen_model::display_drag::Layouts;

    let dir = tempfile::tempdir().unwrap();
    let open = || Store::open(dir.path(), Some("e2e"));
    let text = r#"[{"left":[-1920.0,0.0,1920.0,1080.0],"main":[0.0,0.0,1728.0,1117.0]}]"#;
    let layouts = Layouts::decode(text).unwrap();
    assert!(open().put(&layouts));
    assert_eq!(open().get::<Layouts>().unwrap().encode(), text);
    assert!(Store::open(dir.path(), None).get::<Layouts>().is_none());
}

#[test]
fn display_layouts_decode_caps_oversized_records_and_rejects_corrupted_json() {
    use agent_screen_model::display_drag::Layouts;

    let entry = |i: usize| {
        format!(r#"{{"main-{i}":[0.0,0.0,1728.0,1117.0],"side-{i}":[1728.0,0.0,1920.0,1080.0]}}"#)
    };
    let oversized = format!("[{}]", (0..40).map(entry).collect::<Vec<_>>().join(","));
    let decoded = Layouts::decode(&oversized).unwrap();
    assert_eq!(decoded.len(), Layouts::MAX);
    let expected = format!(
        "[{}]",
        (0..Layouts::MAX).map(entry).collect::<Vec<_>>().join(",")
    );
    assert_eq!(decoded.encode(), expected);

    let dir = tempfile::tempdir().unwrap();
    assert!(Store::open(dir.path(), Some("e2e")).put(&Layouts::default()));
    let db = rusqlite::Connection::open(dir.path().join("state-e2e.sqlite3")).unwrap();
    db.execute(
        "INSERT OR REPLACE INTO record (key, value, updated_ms) VALUES ('display-layouts', ?1, 1)",
        rusqlite::params![oversized],
    )
    .unwrap();
    let from_disk = Store::open(dir.path(), Some("e2e"))
        .get::<Layouts>()
        .unwrap();
    assert_eq!(from_disk.len(), Layouts::MAX);
    assert_eq!(from_disk.encode(), expected);

    db.execute(
        "INSERT OR REPLACE INTO record (key, value, updated_ms) VALUES ('display-layouts', 'not json', 2)",
        [],
    )
    .unwrap();
    assert!(
        Store::open(dir.path(), Some("e2e"))
            .get::<Layouts>()
            .is_none()
    );

    let duplicate = format!("[{},{}]", entry(0), entry(0));
    assert_eq!(Layouts::decode(&duplicate).unwrap().len(), 1);

    assert!(Layouts::decode("not json").is_none());
    assert!(Layouts::decode("{}").is_none());
    assert!(Layouts::decode(r#"[{"main":[0.0,0.0]}]"#).is_none());
    assert!(Layouts::decode(r#"[{"main":["x",0.0,100.0,100.0]}]"#).is_none());
    let trailing_corrupt = format!(
        "[{},{}]",
        (0..Layouts::MAX).map(entry).collect::<Vec<_>>().join(","),
        r#"{"bad":[1.0,2.0]}"#
    );
    assert!(Layouts::decode(&trailing_corrupt).is_none());
}

#[test]
fn markers_match_without_case() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    fs_err::write(dir.join("State-Work.sqlite3.corrupt-3.marker"), b"").unwrap();
    assert!(set_aside_exists(&dir.join("state-work.sqlite3")));
    assert!(!set_aside_exists(&dir.join("state-other.sqlite3")));
    fs_err::write(dir.join("State-Work.sqlite3.corrupt-1"), b"").unwrap();
    prune_set_aside(&dir.join("state-work.sqlite3"), 3);
    assert!(!dir.join("State-Work.sqlite3.corrupt-1").exists());
    assert!(dir.join("State-Work.sqlite3.corrupt-3.marker").exists());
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
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let path = dir.join("state.sqlite3");
    fs_err::write(&path, b"garbage").unwrap();
    fs_err::write(dir.join("state.sqlite3.corrupt-1"), b"older").unwrap();
    // The copy's name is taken by a folder that isn't empty: the
    // database can't move there and is deleted instead.
    let taken = dir.join("state.sqlite3.corrupt-42");
    fs_err::create_dir_all(taken.join("in")).unwrap();

    assert!(quarantine(&path, 42));
    assert!(!path.exists());
    assert!(dir.join("state.sqlite3.corrupt-42.marker").exists());
    // Nothing earlier goes before the replacement opens.
    assert!(dir.join("state.sqlite3.corrupt-1").exists());
    fs_err::remove_dir_all(&taken).unwrap();
    fs_err::remove_file(dir.join("state.sqlite3.corrupt-1")).unwrap();
    // The marker alone says a database was here.
    assert!(set_aside_exists(&path));

    // Once the replacement works, only this copy's files stay.
    fs_err::write(dir.join("state.sqlite3.corrupt-7"), b"old").unwrap();
    fs_err::write(dir.join("state.sqlite3-wal.corrupt-7"), b"old").unwrap();
    prune_set_aside(&path, 42);
    let mut left: Vec<String> = fs_err::read_dir(dir)
        .unwrap()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    left.sort();
    assert_eq!(left, ["state.sqlite3.corrupt-42.marker"]);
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
