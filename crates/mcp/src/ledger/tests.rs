use super::*;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU64, Ordering};

/// Pid 666 is a new process every time it is asked about; any other
/// pid is the same one throughout.
fn identify(pid: i64) -> Option<Identity> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let start_us = match pid {
        666 => NEXT.fetch_add(1, Ordering::Relaxed),
        p if p > 0 => p as u64,
        _ => return None,
    };
    Some(Identity {
        start_us,
        executable: format!("/Applications/App{pid}.app/Contents/MacOS/App"),
    })
}

fn ledger() -> Ledger {
    Ledger {
        identify,
        ..Ledger::default()
    }
}

/// A store for one test, shared by its runs as the app's would be.
fn store() -> &'static Store {
    Box::leak(Box::new(Store::open_in_memory()))
}

/// The ledger record's text.
fn saved(store: &Store) -> String {
    store
        .dump()
        .scopes
        .into_iter()
        .flat_map(|s| s.rows)
        .find(|r| r.key == "ledger")
        .map(|r| r.value)
        .unwrap_or_default()
}

#[test]
fn turns_survive_a_restart_until_adopted() {
    let file = store();
    let first = Ledger::persistent_with(file, identify, None);
    let turn = SavedTurn {
        window: 123,
        pid: 100,
        app: "WeCom".into(),
        turn: "free".into(),
        from: Some("watcher".into()),
        purpose: None,
    };
    let mut l = live(7, "s", &[100]);
    l.turns = vec![turn.clone()];
    first.sync(&[l]);
    let record: Value = serde_json::from_str(&saved(file)).unwrap();
    assert_eq!(
        record["displays"][0]["turns"],
        json!([{"window":123,"pid":100,"app":"WeCom","turn":"free","from":"watcher"}])
    );
    let second = Ledger::persistent_with(file, identify, None);
    assert_eq!(second.orphan_turns("s"), vec![turn]);
    assert!(second.orphan_turns("other").is_empty());
    second.adopted("s");
    assert!(second.orphan_turns("s").is_empty());
}

fn live(display: u64, session: &str, apps: &[i64]) -> Live {
    Live {
        display,
        kind: DisplayKind::Virtual,
        session: session.into(),
        apps: apps.to_vec(),
        turns: Vec::new(),
    }
}

fn live_user(display: u64, session: &str) -> Live {
    Live {
        display,
        kind: DisplayKind::User,
        session: session.into(),
        apps: Vec::new(),
        turns: Vec::new(),
    }
}

#[test]
fn after_a_restart_no_display_adopts_an_app_the_user_took_back() {
    let file = store();
    let first = Ledger::persistent_with(file, identify, None);
    first.sync(&[live(7, "s", &[100, 101])]);
    // The user took TextEdit (100) back: the model's display 7 no
    // longer counts it as its own.
    first.sync(&[live(7, "s", &[101])]);
    drop(first);

    let second = Ledger::persistent_with(file, identify, None);
    assert_eq!(second.ended_with_app(7, "s"), Some(DisplayKind::Virtual));
    assert_eq!(second.orphans("s"), Some(vec![(7, vec![101])]));
}

#[test]
fn a_display_that_ended_before_the_restart_is_not_said_to_end_with_the_app() {
    let file = store();
    let first = Ledger::persistent_with(file, identify, None);
    first.sync(&[live(7, "s", &[100]), live(8, "s", &[200])]);
    // The user closed display 8; its app stays theirs (ADR 0016).
    first.sync(&[live(7, "s", &[100])]);
    drop(first);

    let second = Ledger::persistent_with(file, identify, None);
    assert_eq!(second.ended_with_app(7, "s"), Some(DisplayKind::Virtual));
    assert_eq!(second.ended_with_app(8, "s"), None);
    assert_eq!(second.orphans("s"), Some(vec![(7, vec![100])]));
}

#[test]
fn orphans_wait_for_a_create_display_that_succeeds() {
    let file = store();
    let first = Ledger::persistent_with(file, identify, None);
    first.sync(&[live(7, "s", &[100])]);
    drop(first);

    let second = Ledger::persistent_with(file, identify, None);
    // The first create_display after the restart was refused.
    assert_eq!(second.orphans("s"), Some(vec![(7, vec![100])]));
    // The retry still hands them on, and only once it made a display.
    assert_eq!(second.orphans("s"), Some(vec![(7, vec![100])]));
    second.adopted("s");
    assert_eq!(second.orphans("s"), None);
}

#[test]
fn the_app_keeps_its_own_run_and_the_host_notes_are_left_out() {
    let file = store();
    let first = Ledger::persistent_with(file, identify, None);
    first.sync(&[live(7, "s", &[100])]);
    // The host's notes come after the model's and would undo them.
    first.made_display(7, DisplayKind::Virtual, "s", false);
    first.started_app(9, 300);
    // An app keeps the process it was noted with.
    first.sync(&[live(7, "s", &[100, 666])]);
    first.sync(&[live(7, "s", &[100, 666])]);
    drop(first);

    let second = Ledger::persistent_with(file, identify, None);
    assert_eq!(second.orphans("s"), Some(vec![(7, vec![100])]));
    assert_eq!(second.ended_with_app(9, "s"), None);
}

#[test]
fn a_display_ends_with_the_connection_it_was_made_on() {
    let ledger = ledger();
    ledger.connected();
    ledger.made_display(7, DisplayKind::Virtual, "a", false);
    assert_eq!(ledger.ended_with_app(7, "a"), None);
    ledger.connected();
    assert_eq!(ledger.ended_with_app(7, "a"), Some(DisplayKind::Virtual));
    // Another session's, or none: the app's own answer stands.
    assert_eq!(ledger.ended_with_app(7, "b"), None);
    assert_eq!(ledger.ended_with_app(8, "a"), None);
    // The restarted app gave the id to a new display.
    ledger.made_display(7, DisplayKind::Virtual, "a", false);
    assert_eq!(ledger.ended_with_app(7, "a"), None);
}

#[test]
fn a_user_display_ended_with_app_reports_user_kind_and_never_orphans() {
    let file = store();
    let first = Ledger::persistent_with(file, identify, None);
    first.sync(&[live_user(1, "s")]);
    drop(first);

    let second = Ledger::persistent_with(file, identify, None);
    assert_eq!(second.ended_with_app(1, "s"), Some(DisplayKind::User));
    assert_eq!(second.orphans("s"), None);
}

#[test]
fn the_next_display_adopts_the_apps_started_on_ended_ones_once() {
    let ledger = ledger();
    ledger.connected();
    assert_eq!(ledger.orphans("a"), None);
    ledger.made_display(7, DisplayKind::Virtual, "a", false);
    ledger.started_app(7, 100);
    ledger.started_app(7, 101);
    // An app for a display this ledger doesn't know isn't kept.
    ledger.started_app(9, 102);
    assert_eq!(ledger.orphans("a"), None);
    ledger.connected();
    assert_eq!(ledger.orphans("a"), Some(vec![(7, vec![100, 101])]));
    ledger.adopted("a");
    assert_eq!(ledger.orphans("a"), None);
    // A display with no apps still says the app quit.
    ledger.made_display(8, DisplayKind::Virtual, "a", false);
    ledger.connected();
    assert_eq!(ledger.orphans("a"), Some(vec![(8, vec![])]));
}

#[test]
fn a_session_adopts_only_its_own_apps_by_the_display_they_were_on() {
    let ledger = ledger();
    ledger.connected();
    ledger.made_display(7, DisplayKind::Virtual, "a", false);
    ledger.started_app(7, 100);
    ledger.made_display(8, DisplayKind::Virtual, "a", false);
    ledger.started_app(8, 101);
    ledger.made_display(9, DisplayKind::Virtual, "b", false);
    ledger.started_app(9, 200);
    ledger.connected();
    // The app gave id 9 to session a's new display: b's apps stay b's.
    ledger.made_display(9, DisplayKind::Virtual, "a", false);
    assert_eq!(
        ledger.orphans("a"),
        Some(vec![(7, vec![100]), (8, vec![101])])
    );
    assert_eq!(ledger.orphans("b"), Some(vec![(9, vec![200])]));
    assert_eq!(ledger.orphans("c"), None);
}

#[test]
fn a_display_id_made_again_forgets_the_apps_of_the_display_before() {
    let ledger = ledger();
    ledger.connected();
    ledger.made_display(7, DisplayKind::Virtual, "a", false);
    ledger.started_app(7, 100);
    // Reused by its own session: the apps stay.
    ledger.made_display(7, DisplayKind::Virtual, "a", true);
    ledger.started_app(7, 101);
    // Session a ended it; the app handed the spare back to b as 7.
    ledger.made_display(7, DisplayKind::Virtual, "b", false);
    ledger.started_app(7, 200);
    ledger.connected();
    assert_eq!(ledger.orphans("a"), None);
    assert_eq!(ledger.orphans("b"), Some(vec![(7, vec![200])]));
}

#[test]
fn a_pid_another_process_has_now_is_never_adopted() {
    let ledger = ledger();
    ledger.connected();
    ledger.made_display(7, DisplayKind::Virtual, "a", false);
    ledger.started_app(7, 100);
    // macOS gave pid 666 to another process after launch_app.
    ledger.started_app(7, 666);
    ledger.connected();
    assert_eq!(ledger.orphans("a"), Some(vec![(7, vec![100])]));
}

#[test]
fn the_ledger_json_of_an_earlier_version_is_read_once() {
    let dir = std::env::temp_dir().join(format!("as-ledger-legacy-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("ledger-t.json"),
        r#"[{"display":3,"session":"s","apps":[{"pid":501,"process":null}]}]"#,
    )
    .unwrap();
    let store: &'static Store = Box::leak(Box::new(Store::open(&dir, Some("t"))));
    let first = Ledger::persistent_with(store, identify, None);
    assert_eq!(first.ended_with_app(3, "s"), Some(DisplayKind::Virtual));
    drop(first);
    // This run wrote its own, with none: the file is not read again.
    let second = Ledger::persistent_with(store, identify, None);
    assert_eq!(second.ended_with_app(3, "s"), None);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_ledger_json_from_before_the_mac_booted_is_dropped_on_import() {
    let dir = std::env::temp_dir().join(format!("as-ledger-preboot-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("ledger-t.json");
    std::fs::write(
        &file,
        r#"[{"display":3,"session":"s","apps":[{"pid":501,"process":null}]}]"#,
    )
    .unwrap();
    // Written an hour before the Mac booted.
    let boot = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
    let written = boot - std::time::Duration::from_secs(3600);
    std::fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(written)
        .unwrap();
    let store: &'static Store = Box::leak(Box::new(Store::open(&dir, Some("t"))));
    let first = Ledger::persistent_with(store, identify, Some(boot));
    assert_eq!(first.ended_with_app(3, "s"), None);
    assert_eq!(first.orphans("s"), None);
    drop(first);

    // The same file written after the boot is this boot's last run.
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        &file,
        r#"[{"display":3,"session":"s","apps":[{"pid":501,"process":null}]}]"#,
    )
    .unwrap();
    let store: &'static Store = Box::leak(Box::new(Store::open(&dir, Some("t"))));
    let current = Ledger::persistent_with(store, identify, Some(boot));
    assert_eq!(current.ended_with_app(3, "s"), Some(DisplayKind::Virtual));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_ledger_written_before_the_mac_booted_is_dropped() {
    let file = store();
    let first = Ledger::persistent_with(file, identify, None);
    first.sync(&[live(3, "s", &[501])]);
    drop(first);

    let booted_after = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
    let after_boot = Ledger::persistent_with(file, identify, Some(booted_after));
    assert_eq!(after_boot.ended_with_app(3, "s"), None);
    assert_eq!(after_boot.orphans("s"), None);
}

#[test]
fn the_apps_ledger_outlives_its_run_and_only_one() {
    let file = store();

    let first = Ledger::persistent_with(file, identify, None);
    first.sync(&[live(3, "claude-code:s", &[501])]);
    // The app aborts here: nothing else is written.
    drop(first);

    let second = Ledger::persistent_with(file, identify, None);
    // A reconnecting pipe's connection is still this run.
    second.connected();
    assert_eq!(
        second.ended_with_app(3, "claude-code:s"),
        Some(DisplayKind::Virtual)
    );
    assert_eq!(second.ended_with_app(3, "codex:t"), None);
    assert_eq!(second.orphans("claude-code:s"), Some(vec![(3, vec![501])]));
    second.sync(&[live(4, "codex:t", &[])]);
    drop(second);

    // The run before last is gone; only the last run's displays stay.
    let third = Ledger::persistent_with(file, identify, None);
    assert_eq!(third.ended_with_app(3, "claude-code:s"), None);
    assert_eq!(
        third.ended_with_app(4, "codex:t"),
        Some(DisplayKind::Virtual)
    );
}

#[test]
fn a_user_display_detached_in_this_run_did_not_end_with_the_app() {
    let file = store();
    let first = Ledger::persistent_with(file, identify, None);
    first.sync(&[live_user(1, "s")]);
    drop(first);

    let second = Ledger::persistent_with(file, identify, None);
    // Before the session reaches the display again, the app quit.
    assert_eq!(second.ended_with_app(1, "s"), Some(DisplayKind::User));
    second.sync(&[live_user(1, "s")]);
    assert_eq!(second.ended_with_app(1, "s"), None);
    // The user detaches it: the app's own error stands.
    second.sync(&[]);
    assert_eq!(second.ended_with_app(1, "s"), None);
}

#[test]
fn a_virtual_display_ended_in_this_run_did_not_end_with_the_app() {
    let file = store();
    let first = Ledger::persistent_with(file, identify, None);
    first.sync(&[live(3, "s", &[501])]);
    drop(first);

    let second = Ledger::persistent_with(file, identify, None);
    second.sync(&[live(3, "s", &[])]);
    second.sync(&[]);
    assert_eq!(second.ended_with_app(3, "s"), None);
}

#[test]
fn orphans_stay_until_adopted_when_the_id_ended_in_this_run() {
    let file = store();
    let first = Ledger::persistent_with(file, identify, None);
    let turn = SavedTurn {
        window: 9,
        pid: 501,
        app: "App".into(),
        turn: "free".into(),
        from: None,
        purpose: None,
    };
    let mut display = live(3, "s", &[501]);
    display.turns = vec![turn.clone()];
    first.sync(&[display]);
    drop(first);

    let second = Ledger::persistent_with(file, identify, None);
    second.sync(&[live(3, "s", &[])]);
    second.sync(&[]);
    assert_eq!(second.ended_with_app(3, "s"), None);
    assert_eq!(second.orphans("s"), Some(vec![(3, vec![501])]));
    assert_eq!(second.orphan_turns("s"), vec![turn]);
    second.adopted("s");
    assert_eq!(second.orphans("s"), None);
    assert!(second.orphan_turns("s").is_empty());
}

#[test]
fn another_session_that_did_not_come_back_still_ended_with_the_app() {
    // Seed both historical entries in separate earlier runs of one ledger
    // so both resolve as app-quit before session "s" comes back.
    let ledger = ledger();
    ledger.connected();
    ledger.made_display(3, DisplayKind::Virtual, "s", false);
    ledger.connected();
    ledger.made_display(3, DisplayKind::Virtual, "t", false);
    ledger.connected();
    assert_eq!(ledger.ended_with_app(3, "s"), Some(DisplayKind::Virtual));
    assert_eq!(ledger.ended_with_app(3, "t"), Some(DisplayKind::Virtual));

    // Only "s" returns and then ends in the current run; "t" still ended
    // with the app.
    ledger.sync(&[live(3, "s", &[])]);
    ledger.sync(&[]);
    assert_eq!(ledger.ended_with_app(3, "s"), None);
    assert_eq!(ledger.ended_with_app(3, "t"), Some(DisplayKind::Virtual));
}

#[test]
fn a_new_v1_connection_forgets_what_the_last_run_saw() {
    let ledger = ledger();
    ledger.connected();
    ledger.made_display(7, DisplayKind::Virtual, "a", false);
    assert_eq!(ledger.ended_with_app(7, "a"), None);
    ledger.connected();
    assert_eq!(ledger.ended_with_app(7, "a"), Some(DisplayKind::Virtual));
    // Seen again in the new run, then another restart.
    ledger.made_display(7, DisplayKind::Virtual, "a", false);
    assert_eq!(ledger.ended_with_app(7, "a"), None);
    ledger.connected();
    assert_eq!(ledger.ended_with_app(7, "a"), Some(DisplayKind::Virtual));
}
