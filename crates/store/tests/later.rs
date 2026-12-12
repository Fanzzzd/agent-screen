//! Writes the caller doesn't wait for: `update_later` returns at once
//! while another process holds the write lock, and its writes land in
//! order once the lock is free.

use agent_screen_store::records::Identities;
use agent_screen_store::{Record, Scope, Store};
use rusqlite::Connection;
use std::path::PathBuf;
use std::time::{Duration, Instant};

fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("as-later-{name}-{}", std::process::id()));
    if dir.exists() {
        assert!(std::fs::remove_dir_all(&dir).is_ok());
    }
    assert!(std::fs::create_dir_all(&dir).is_ok());
    dir
}

#[derive(Default, Debug, PartialEq)]
struct Log(String);

impl Record for Log {
    const KEY: &'static str = "log";
    const SCOPE: Scope = Scope::Instance;
    fn decode(text: &str) -> Option<Self> {
        Some(Self(text.into()))
    }
    fn encode(&self) -> String {
        self.0.clone()
    }
}

fn remember(store: &Store, serial: &str, uuid: &str) {
    let (serial, uuid) = (serial.to_string(), uuid.to_string());
    store.update(|Identities(mut all)| {
        all.insert(serial, uuid);
        ((), Some(Identities(all)))
    });
}

/// The hang: another process (the e2e instance, a second app) holds
/// `machine.sqlite3`'s write lock, and an `update` waits for it.
#[test]
fn an_update_waits_for_another_process_holding_the_write_lock() {
    let dir = folder("update-waits");
    let store = Store::open(&dir, None);
    remember(&store, "1", "A");
    let other = Connection::open(dir.join("machine.sqlite3")).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    std::thread::scope(|s| {
        let writer = s.spawn(|| {
            let started = Instant::now();
            remember(&store, "2", "B");
            started.elapsed()
        });
        std::thread::sleep(Duration::from_millis(600));
        other.execute_batch("ROLLBACK").unwrap();
        let waited = writer.join().unwrap();
        assert!(waited >= Duration::from_millis(500), "{waited:?}");
    });
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn an_update_later_never_waits_for_another_processs_write_lock() {
    let dir = folder("later-never-waits");
    let store: &'static Store = Box::leak(Box::new(Store::open(&dir, None)));
    remember(store, "1", "A");
    let other = Connection::open(dir.join("machine.sqlite3")).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    let started = Instant::now();
    for (serial, uuid) in [("2", "B"), ("2", "C"), ("3", "D")] {
        store.update_later(move |Identities(mut all)| {
            all.insert(serial.into(), uuid.into());
            Some(Identities(all))
        });
    }
    assert!(
        started.elapsed() < Duration::from_millis(50),
        "{:?}",
        started.elapsed()
    );
    // Nothing lands while the lock is held, and settle gives up in time.
    let settling = Instant::now();
    assert!(!store.settle(Duration::from_millis(200)));
    assert!(settling.elapsed() < Duration::from_millis(400));
    // A read meanwhile never waits either, and sees the last write.
    let read = Instant::now();
    let seen = store.get::<Identities>().unwrap().0;
    assert!(read.elapsed() < Duration::from_millis(200));
    assert_eq!(seen.get("2"), None);
    other.execute_batch("ROLLBACK").unwrap();
    assert!(store.settle(Duration::from_secs(5)));
    let all = store.get::<Identities>().unwrap().0;
    assert_eq!(all.get("1").map(String::as_str), Some("A"));
    // In the order they were queued.
    assert_eq!(all.get("2").map(String::as_str), Some("C"));
    assert_eq!(all.get("3").map(String::as_str), Some("D"));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn queued_writes_keep_their_order_with_the_callers_own() {
    let store: &'static Store = Box::leak(Box::new(Store::open_in_memory()));
    for word in ["a", "b", "c"] {
        store.update_later(move |Log(text)| Some(Log(text + word)));
    }
    assert!(store.settle(Duration::from_secs(5)));
    assert_eq!(store.get::<Log>(), Some(Log("abc".into())));
    // A job that panics loses only its own write.
    store.update_later(|_: Log| panic!("a bad job"));
    store.update_later(|Log(text)| Some(Log(text + "d")));
    assert!(store.settle(Duration::from_secs(5)));
    assert_eq!(store.get::<Log>(), Some(Log("abcd".into())));
    assert!(store.settle(Duration::ZERO));
}
