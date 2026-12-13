//! Writes the caller doesn't wait for: `update_later` returns at once
//! while another process holds the write lock, and its writes land in
//! order once the lock is free.

use agent_screen_model::model::SerialSizes;
use agent_screen_store::records::Identities;
use agent_screen_store::{Record, Scope, Store, Unreadable};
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

/// Never-saved is `Ok(None)`; a row that doesn't decode is `Err`, so a
/// copy in memory never takes it for empty.
#[test]
fn try_get_tells_a_missing_record_from_an_unreadable_one() {
    let store = Store::open_in_memory();
    assert_eq!(store.try_get::<SerialSizes>(), Ok(None));
    let mut sizes = SerialSizes::default();
    sizes.leased(1, (800, 600), 1);
    assert!(store.put(&sizes));
    assert_eq!(store.try_get::<SerialSizes>(), Ok(Some(sizes)));
    assert!(store.put(&Log("not json".into())));
    assert_eq!(store.try_get::<Garbled>(), Err(Unreadable));
    assert_eq!(store.get::<Garbled>(), None);
}

/// The `log` row, read as a record that wants JSON.
#[derive(Debug, PartialEq)]
struct Garbled;

impl Record for Garbled {
    const KEY: &'static str = "log";
    const SCOPE: Scope = Scope::Instance;
    fn decode(text: &str) -> Option<Self> {
        text.starts_with('{').then_some(Self)
    }
    fn encode(&self) -> String {
        "{}".into()
    }
}

/// #489: instance A queues a display's identity while another process
/// holds `machine.sqlite3`'s write lock, and the display goes. Instance
/// B's reclaim settles only its own queue, so it read `identities`
/// without A's and dropped that display's record. A's hold now keeps B's
/// reclaim back until the identity is saved, and only then lets it read.
#[test]
fn another_instances_reclaim_waits_for_a_held_identity() {
    let dir = folder("identity-hold");
    let a: &'static Store = Box::leak(Box::new(Store::open(&dir, None)));
    let b: &'static Store = Box::leak(Box::new(Store::open(&dir, Some("e2e"))));
    remember(a, "1", "A");
    let other = Connection::open(dir.join("machine.sqlite3")).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    // A: the hold comes before the display, the write after it.
    let hold = a.hold_identity(Duration::from_secs(1));
    assert!(hold.is_some());
    a.update_later_holding(hold, |Identities(mut all)| {
        all.insert("3".into(), "C".into());
        Some(Identities(all))
    });
    // B settles its own queue, which is empty, but can't start reclaim.
    assert!(b.settle(Duration::from_secs(1)));
    let started = Instant::now();
    assert!(b.reclaim_identities(Duration::from_millis(300)).is_none());
    assert!(started.elapsed() >= Duration::from_millis(300));
    // Past SQLite's 5 s wait A's first write fails; the hold stays while
    // it tries again.
    std::thread::sleep(Duration::from_millis(5800));
    assert!(b.reclaim_identities(Duration::ZERO).is_none());
    other.execute_batch("ROLLBACK").unwrap();
    // Once A's write lands, B reclaims and reads A's identity.
    let reclaiming = b.reclaim_identities(Duration::from_secs(5));
    assert!(reclaiming.is_some());
    let kept = b.get::<Identities>().unwrap().0;
    assert_eq!(kept.get("3").map(String::as_str), Some("C"));
    // While B reclaims, no instance takes a hold: a new display waits.
    assert!(a.hold_identity(Duration::from_millis(100)).is_none());
    drop(reclaiming);
    assert!(a.hold_identity(Duration::from_millis(100)).is_some());
    // Holds share: two displays coming at once never wait for each other,
    // and a shared copy keeps the lock after the first goes.
    let first = a.hold_identity(Duration::ZERO).unwrap();
    assert!(b.hold_identity(Duration::ZERO).is_some());
    let copy = first.share();
    drop(first);
    assert!(b.reclaim_identities(Duration::from_millis(100)).is_none());
    drop(copy);
    assert!(b.reclaim_identities(Duration::from_millis(100)).is_some());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn identity_locks_in_memory_never_wait() {
    let store = Store::open_in_memory();
    let reclaiming = store.reclaim_identities(Duration::ZERO);
    assert!(reclaiming.is_some());
    assert!(store.hold_identity(Duration::ZERO).is_some());
}
