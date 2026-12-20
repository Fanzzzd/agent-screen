//! Recovery lock edge cases: unreadable lock paths and held exclusive locks.

use agent_screen_store::{Health, Record, Scope, Store};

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
    let lock = fs_err::OpenOptions::new()
        .read(true)
        .write(true)
        .open(dir.path().join("state.sqlite3.recover.lock"))
        .unwrap();
    lock.try_lock().unwrap();
    let dump = Store::open(dir.path(), None).dump();
    assert_eq!(dump.health(), Health::Unreadable);
    assert!(dump.scopes[0].rows.is_empty());
}
