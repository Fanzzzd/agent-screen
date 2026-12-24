use super::*;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

const LEGACY_JSON: &str = r#"[{"display":3,"session":"s","apps":[{"pid":501,"process":null}]}]"#;

/// Pid 666 is a new process every time it is asked about; any other
/// pid is the same one throughout.
fn identify(pid: i64) -> Option<Identity> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let start_us = match pid {
        666 => NEXT.fetch_add(1, Ordering::Relaxed),
        p if p > 0 => p.cast_unsigned(),
        _ => return None,
    };
    Some(Identity {
        start_us,
        executable: format!("/Applications/App{pid}.app/Contents/MacOS/App"),
    })
}

fn connected_ledger() -> Ledger {
    let l = Ledger {
        identify,
        ..Ledger::default()
    };
    l.connected();
    l
}

/// A store for one test, shared by its runs as the app's would be.
fn store() -> &'static Store {
    Box::leak(Box::new(Store::open_in_memory()))
}

fn open(file: &'static Store, boot: Option<SystemTime>) -> Ledger {
    Ledger::persistent_with(file, identify, boot)
}

fn after_restart(syncs: &[&[Live]]) -> (&'static Store, Ledger) {
    let file = store();
    let first = open(file, None);
    for displays in syncs {
        first.sync(displays);
    }
    drop(first);
    (file, open(file, None))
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
        kind: DisplayKind::User,
        ..live(display, session, &[])
    }
}

fn free_turn(window: u32, pid: i64, app: &str, from: Option<&str>) -> SavedTurn {
    SavedTurn {
        window,
        pid,
        app: app.into(),
        turn: "free".into(),
        from: from.map(String::from),
        purpose: None,
    }
}

fn start_virtual(ledger: &Ledger, id: u64, session: &str, pids: &[i64]) {
    ledger.made_display(id, DisplayKind::Virtual, session, false);
    for &pid in pids {
        ledger.started_app(id, pid);
    }
}

struct LegacyDir {
    root: tempfile::TempDir,
    next: std::cell::Cell<usize>,
}

impl LegacyDir {
    fn new(tag: &str) -> Self {
        Self {
            root: tempfile::Builder::new()
                .prefix(&format!("as-ledger-{tag}-"))
                .tempdir()
                .unwrap(),
            next: std::cell::Cell::new(0),
        }
    }

    fn seed(&self, modified: Option<SystemTime>) -> &'static Store {
        let run = self.next.get();
        self.next.set(run + 1);
        let dir = self.root.path().join(format!("run-{run}"));
        fs_err::create_dir_all(&dir).unwrap();
        let file = dir.join("ledger-t.json");
        fs_err::write(&file, LEGACY_JSON).unwrap();
        if let Some(time) = modified {
            fs_err::OpenOptions::new()
                .write(true)
                .open(&file)
                .unwrap()
                .file()
                .set_modified(time)
                .unwrap();
        }
        Box::leak(Box::new(Store::open(&dir, Some("t"))))
    }
}

#[test]
fn turns_survive_a_restart_until_adopted() {
    let file = store();
    let first = open(file, None);
    let turn = free_turn(123, 100, "WeCom", Some("watcher"));
    let mut l = live(7, "s", &[100]);
    l.turns = vec![turn.clone()];
    first.sync(&[l]);
    let record: Value = serde_json::from_str(&saved(file)).unwrap();
    assert_eq!(
        record["displays"][0]["turns"],
        json!([{"window":123,"pid":100,"app":"WeCom","turn":"free","from":"watcher"}])
    );
    let second = open(file, None);
    assert_eq!(second.orphan_turns("s"), vec![turn]);
    assert!(second.orphan_turns("other").is_empty());
    second.adopted("s");
    assert!(second.orphan_turns("s").is_empty());
}

#[test]
fn after_a_restart_no_display_adopts_an_app_the_user_took_back() {
    // The user took TextEdit (100) back: the model's display 7 no
    // longer counts it as its own.
    let (_, second) = after_restart(&[&[live(7, "s", &[100, 101])], &[live(7, "s", &[101])]]);
    assert_eq!(second.ended_with_app(7, "s"), Some(DisplayKind::Virtual));
    assert_eq!(second.orphans("s"), Some(vec![(7, vec![101])]));
}

#[test]
fn a_display_that_ended_before_the_restart_is_not_said_to_end_with_the_app() {
    // The user closed display 8; its app stays theirs (ADR 0016).
    let (_, second) = after_restart(&[
        &[live(7, "s", &[100]), live(8, "s", &[200])],
        &[live(7, "s", &[100])],
    ]);
    assert_eq!(second.ended_with_app(7, "s"), Some(DisplayKind::Virtual));
    assert_eq!(second.ended_with_app(8, "s"), None);
    assert_eq!(second.orphans("s"), Some(vec![(7, vec![100])]));
}

#[test]
fn orphans_wait_for_a_create_display_that_succeeds() {
    let (_, second) = after_restart(&[&[live(7, "s", &[100])]]);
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
    let first = open(file, None);
    first.sync(&[live(7, "s", &[100])]);
    // The host's notes come after the model's and would undo them.
    start_virtual(&first, 7, "s", &[]);
    first.started_app(9, 300);
    // An app keeps the process it was noted with.
    first.sync(&[live(7, "s", &[100, 666])]);
    first.sync(&[live(7, "s", &[100, 666])]);
    drop(first);

    let second = open(file, None);
    assert_eq!(second.orphans("s"), Some(vec![(7, vec![100])]));
    assert_eq!(second.ended_with_app(9, "s"), None);
}

#[test]
fn a_display_ends_with_the_connection_it_was_made_on() {
    let ledger = connected_ledger();
    start_virtual(&ledger, 7, "a", &[]);
    assert_eq!(ledger.ended_with_app(7, "a"), None);
    ledger.connected();
    assert_eq!(ledger.ended_with_app(7, "a"), Some(DisplayKind::Virtual));
    // Another session's, or none: the app's own answer stands.
    assert_eq!(ledger.ended_with_app(7, "b"), None);
    assert_eq!(ledger.ended_with_app(8, "a"), None);
    // The restarted app gave the id to a new display.
    start_virtual(&ledger, 7, "a", &[]);
    assert_eq!(ledger.ended_with_app(7, "a"), None);
}

#[test]
fn a_user_display_ended_with_app_reports_user_kind_and_never_orphans() {
    let (_, second) = after_restart(&[&[live_user(1, "s")]]);
    assert_eq!(second.ended_with_app(1, "s"), Some(DisplayKind::User));
    assert_eq!(second.orphans("s"), None);
}

#[test]
fn the_next_display_adopts_the_apps_started_on_ended_ones_once() {
    let ledger = connected_ledger();
    assert_eq!(ledger.orphans("a"), None);
    start_virtual(&ledger, 7, "a", &[100, 101]);
    // An app for a display this ledger doesn't know isn't kept.
    ledger.started_app(9, 102);
    assert_eq!(ledger.orphans("a"), None);
    ledger.connected();
    assert_eq!(ledger.orphans("a"), Some(vec![(7, vec![100, 101])]));
    ledger.adopted("a");
    assert_eq!(ledger.orphans("a"), None);
    // A display with no apps still says the app quit.
    start_virtual(&ledger, 8, "a", &[]);
    ledger.connected();
    assert_eq!(ledger.orphans("a"), Some(vec![(8, vec![])]));
}

#[test]
fn a_session_adopts_only_its_own_apps_by_the_display_they_were_on() {
    let ledger = connected_ledger();
    start_virtual(&ledger, 7, "a", &[100]);
    start_virtual(&ledger, 8, "a", &[101]);
    start_virtual(&ledger, 9, "b", &[200]);
    ledger.connected();
    // The app gave id 9 to session a's new display: b's apps stay b's.
    start_virtual(&ledger, 9, "a", &[]);
    assert_eq!(
        ledger.orphans("a"),
        Some(vec![(7, vec![100]), (8, vec![101])])
    );
    assert_eq!(ledger.orphans("b"), Some(vec![(9, vec![200])]));
    assert_eq!(ledger.orphans("c"), None);
}

#[test]
fn a_display_id_made_again_forgets_the_apps_of_the_display_before() {
    let ledger = connected_ledger();
    start_virtual(&ledger, 7, "a", &[100]);
    // Reused by its own session: the apps stay.
    ledger.made_display(7, DisplayKind::Virtual, "a", true);
    ledger.started_app(7, 101);
    // Session a ended it; the app handed the spare back to b as 7.
    start_virtual(&ledger, 7, "b", &[200]);
    ledger.connected();
    assert_eq!(ledger.orphans("a"), None);
    assert_eq!(ledger.orphans("b"), Some(vec![(7, vec![200])]));
}

#[test]
fn a_pid_another_process_has_now_is_never_adopted() {
    let ledger = connected_ledger();
    // macOS gave pid 666 to another process after launch_app.
    start_virtual(&ledger, 7, "a", &[100, 666]);
    ledger.connected();
    assert_eq!(ledger.orphans("a"), Some(vec![(7, vec![100])]));
}

#[test]
fn the_ledger_json_of_an_earlier_version_is_read_once() {
    let dir = LegacyDir::new("legacy");
    let store = dir.seed(None);
    let first = open(store, None);
    assert_eq!(first.ended_with_app(3, "s"), Some(DisplayKind::Virtual));
    drop(first);
    // This run wrote its own, with none: the file is not read again.
    assert_eq!(open(store, None).ended_with_app(3, "s"), None);
}

#[test]
fn a_ledger_json_from_before_the_mac_booted_is_dropped_on_import() {
    let dir = LegacyDir::new("preboot");
    // Written an hour before the Mac booted.
    let boot = SystemTime::now() - Duration::from_secs(60);
    let written = boot - Duration::from_secs(3600);
    let first = open(dir.seed(Some(written)), Some(boot));
    assert_eq!(first.ended_with_app(3, "s"), None);
    assert_eq!(first.orphans("s"), None);
    drop(first);

    // The same file written after the boot is this boot's last run.
    let current = open(dir.seed(None), Some(boot));
    assert_eq!(current.ended_with_app(3, "s"), Some(DisplayKind::Virtual));
}

#[test]
fn a_ledger_written_before_the_mac_booted_is_dropped() {
    let file = store();
    let first = open(file, None);
    first.sync(&[live(3, "s", &[501])]);
    drop(first);

    let after_boot = open(file, Some(SystemTime::now() + Duration::from_secs(60)));
    assert_eq!(after_boot.ended_with_app(3, "s"), None);
    assert_eq!(after_boot.orphans("s"), None);
}

#[test]
fn the_apps_ledger_outlives_its_run_and_only_one() {
    // The app aborts after syncing: nothing else is written.
    let (file, second) = after_restart(&[&[live(3, "claude-code:s", &[501])]]);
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
    let third = open(file, None);
    assert_eq!(third.ended_with_app(3, "claude-code:s"), None);
    assert_eq!(
        third.ended_with_app(4, "codex:t"),
        Some(DisplayKind::Virtual)
    );
}

#[test]
fn a_user_display_detached_in_this_run_did_not_end_with_the_app() {
    let (_, second) = after_restart(&[&[live_user(1, "s")]]);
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
    let (_, second) = after_restart(&[&[live(3, "s", &[501])]]);
    second.sync(&[live(3, "s", &[])]);
    second.sync(&[]);
    assert_eq!(second.ended_with_app(3, "s"), None);
}

#[test]
fn orphans_stay_until_adopted_when_the_id_ended_in_this_run() {
    let turn = free_turn(9, 501, "App", None);
    let mut display = live(3, "s", &[501]);
    display.turns = vec![turn.clone()];
    let (_, second) = after_restart(&[&[display]]);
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
    let ledger = connected_ledger();
    start_virtual(&ledger, 3, "s", &[]);
    ledger.connected();
    start_virtual(&ledger, 3, "t", &[]);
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
    let ledger = connected_ledger();
    start_virtual(&ledger, 7, "a", &[]);
    assert_eq!(ledger.ended_with_app(7, "a"), None);
    ledger.connected();
    assert_eq!(ledger.ended_with_app(7, "a"), Some(DisplayKind::Virtual));
    // Seen again in the new run, then another restart.
    start_virtual(&ledger, 7, "a", &[]);
    assert_eq!(ledger.ended_with_app(7, "a"), None);
    ledger.connected();
    assert_eq!(ledger.ended_with_app(7, "a"), Some(DisplayKind::Virtual));
}

/// Hold the store's thread, as a disk that stalls would, until the returned
/// sender goes.
fn stall(store: &'static Store) -> std::sync::mpsc::Sender<()> {
    let (go, wait) = std::sync::mpsc::channel();
    store.later(move || {
        wait.recv().ok();
    });
    go
}

fn saved_displays(store: &Store) -> Vec<u64> {
    let value: Value = serde_json::from_str(&saved(store)).unwrap();
    let displays = value["displays"].as_array().unwrap();
    displays
        .iter()
        .map(|d| d["display"].as_u64().unwrap())
        .collect()
}

async fn still_waiting(kept: Kept) -> bool {
    tokio::time::timeout(Duration::from_millis(30), kept.wait())
        .await
        .is_err()
}

#[tokio::test]
async fn a_slow_store_holds_the_reply_back_but_not_the_caller() {
    let file = store();
    let ledger = open(file, None);
    let go = stall(file);

    let kept = ledger.sync_later(&[live(3, "s", &[501])]);
    assert_eq!(saved_displays(file), [0; 0]);
    // The hosts read the new state at once.
    assert_eq!(ledger.ended_with_app(3, "s"), None);
    assert!(still_waiting(ledger.kept()).await);
    // A reply after an unchanged sync still waits for the write under way.
    assert!(still_waiting(ledger.sync_later(&[live(3, "s", &[501])])).await);

    drop(go);
    kept.wait().await;
    assert_eq!(saved_displays(file), [3]);
    assert_eq!(open(file, None).orphans("s"), Some(vec![(3, vec![501])]));
}

#[tokio::test]
async fn the_newest_snapshot_wins_and_ends_the_wait_for_older_ones() {
    let file = store();
    let ledger = open(file, None);
    let go = stall(file);
    let first = ledger.sync_later(&[live(3, "s", &[])]);
    let second = ledger.sync_later(&[live(4, "s", &[])]);
    // Back to what the store has: the waiting snapshots must not land.
    let last = ledger.sync_later(&[]);
    drop(go);
    first.wait().await;
    assert_eq!(saved_displays(file), [0; 0]);
    second.wait().await;
    last.wait().await;

    // One that lands while a queued write waits is not undone by it.
    let go = stall(file);
    let queued = ledger.sync_later(&[live(5, "s", &[])]);
    ledger.sync(&[live(6, "s", &[])]);
    queued.wait().await;
    drop(go);
    assert!(file.settle(Duration::from_secs(5)));
    assert_eq!(saved_displays(file), [6]);
}

#[test]
fn snapshots_from_many_syncs_land_in_order() {
    let file = store();
    let ledger = open(file, None);
    for id in 1..=200 {
        ledger.sync_later(&[live(id, "s", &[])]);
    }
    assert!(file.settle(Duration::from_secs(5)));
    assert_eq!(saved_displays(file), [200]);
}

/// The quit settles the store.
#[test]
fn settling_the_store_writes_a_queued_ledger() {
    let file = store();
    let ledger = open(file, None);
    let go = stall(file);
    ledger.sync_later(&[live(3, "s", &[])]);
    assert!(!file.settle(Duration::from_millis(20)));
    drop(go);
    assert!(file.settle(Duration::from_secs(5)));
    assert_eq!(saved_displays(file), [3]);
}

/// A store whose file can't be used writes in memory only, which is no save:
/// the reply goes all the same, and the next sync tries again.
#[tokio::test]
async fn a_failed_write_ends_the_wait_and_is_tried_again() {
    let dir = tempfile::tempdir().unwrap();
    let not_a_folder = dir.path().join("file");
    fs_err::write(&not_a_folder, "").unwrap();
    let file: &'static Store = Box::leak(Box::new(Store::open(&not_a_folder, None)));
    let ledger = open(file, None);
    let shown = [live(3, "s", &[])];
    let saver = ledger.saver.as_ref().unwrap();
    let failed = ledger.sync_later(&shown);
    failed.wait().await;
    assert!(file.settle(Duration::from_secs(5)));
    assert!(ledger.follow(&shown), "the same displays are noted again");
    saver.write();
    assert!(!still_waiting(ledger.kept()).await);
}

#[tokio::test]
async fn a_v1_ledger_has_nothing_to_wait_for() {
    connected_ledger().sync_later(&[]).wait().await;
}
