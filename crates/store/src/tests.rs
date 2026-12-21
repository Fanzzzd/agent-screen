use super::*;
use crate::migration::legacy_files;
use crate::part::{prune_set_aside, quarantine, set_aside_exists};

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
