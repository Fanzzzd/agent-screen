//! Sealed records through the store's interface (ADR 0036): a good round
//! trip, a hand edit, a row from before seals, an older row put back, a
//! record taken once, a seal of another sealer, a sealer without a key, and
//! a seal voided when a put can't write.

use agent_screen_store::{Check, FileSealer, Record, Scope, Sealed, Sealer, Store};
use rusqlite::Connection;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("as-sealed-{name}-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).expect("the scratch folder is created under the temp dir");
    dir
}

#[derive(Debug, PartialEq, Eq, Clone)]
struct Grant(String);

impl Record for Grant {
    const KEY: &'static str = "grant";
    const SCOPE: Scope = Scope::Instance;
    fn decode(text: &str) -> Option<Self> {
        Some(Self(text.into()))
    }
    fn encode(&self) -> String {
        self.0.clone()
    }
}

fn db(dir: &std::path::Path) -> Connection {
    Connection::open(dir.join("state-t.sqlite3")).expect("the test database opens")
}

fn row(dir: &std::path::Path) -> (String, Option<Vec<u8>>) {
    db(dir)
        .query_row(
            "SELECT value, seal FROM record WHERE key = 'grant'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .expect("the grant row exists")
}

fn put_row(dir: &std::path::Path, value: &str, seal: Option<&[u8]>) {
    db(dir)
        .execute(
            "INSERT INTO record (key, value, seal, updated_ms) VALUES ('grant', ?1, ?2, 0)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, seal = excluded.seal",
            rusqlite::params![value, seal],
        )
        .expect("the grant row is written");
}

fn rejected(why: Check, raw: &str) -> Sealed<Grant> {
    Sealed::Rejected {
        why,
        raw: raw.into(),
    }
}

#[test]
fn a_sealed_record_round_trips_and_a_new_handle_reads_it() {
    let dir = folder("round-trip");
    let store = Store::open(&dir, Some("t"));
    let sealer = FileSealer::open(&dir, Some("t"));
    assert_eq!(store.get_sealed::<Grant>(&sealer), Sealed::Missing);
    assert!(store.put_sealed(&Grant("auto".into()), &sealer));
    assert_eq!(
        store.get_sealed::<Grant>(&sealer),
        Sealed::Good(Grant("auto".into()))
    );
    // The next launch, with new handles, reads it the same.
    let again = Store::open(&dir, Some("t"));
    let sealer = FileSealer::open(&dir, Some("t"));
    assert_eq!(
        again.get_sealed::<Grant>(&sealer),
        Sealed::Good(Grant("auto".into()))
    );
    assert!(again.dump().scopes[0].rows.iter().any(|r| r.sealed));
    let mode = std::fs::metadata(sealer.path())
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_hand_edited_value_is_forged() {
    let dir = folder("forged");
    let store = Store::open(&dir, Some("t"));
    let sealer = FileSealer::open(&dir, Some("t"));
    assert!(store.put_sealed(&Grant("ask".into()), &sealer));
    let (_, seal) = row(&dir);
    put_row(&dir, "yolo", seal.as_deref());
    assert_eq!(
        store.get_sealed::<Grant>(&sealer),
        rejected(Check::Forged, "yolo")
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_row_without_a_seal_is_unsealed() {
    let dir = folder("unsealed");
    let store = Store::open(&dir, Some("t"));
    let sealer = FileSealer::open(&dir, Some("t"));
    assert!(store.put(&Grant("auto".into())));
    assert_eq!(
        store.get_sealed::<Grant>(&sealer),
        rejected(Check::Unsealed, "auto")
    );
    // An unsealed write over a sealed record clears its seal.
    assert!(store.put_sealed(&Grant("auto".into()), &sealer));
    assert!(store.put(&Grant("auto".into())));
    assert_eq!(row(&dir).1, None);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn an_older_sealed_row_put_back_is_stale() {
    let dir = folder("stale");
    let store = Store::open(&dir, Some("t"));
    let sealer = FileSealer::open(&dir, Some("t"));
    assert!(store.put_sealed(&Grant("auto".into()), &sealer));
    let (old, old_seal) = row(&dir);
    assert!(store.put_sealed(&Grant("ask".into()), &sealer));
    put_row(&dir, &old, old_seal.as_deref());
    assert_eq!(
        store.get_sealed::<Grant>(&sealer),
        rejected(Check::Stale, "auto")
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_taken_record_is_gone_and_never_good_again() {
    let dir = folder("take");
    let store = Store::open(&dir, Some("t"));
    let sealer = FileSealer::open(&dir, Some("t"));
    assert_eq!(store.take_sealed::<Grant>(&sealer), Sealed::Missing);
    assert!(store.put_sealed(&Grant("ticket".into()), &sealer));
    let (value, seal) = row(&dir);
    assert_eq!(
        store.take_sealed::<Grant>(&sealer),
        Sealed::Good(Grant("ticket".into()))
    );
    assert_eq!(store.get_sealed::<Grant>(&sealer), Sealed::Missing);
    // The same row put back is spent.
    put_row(&dir, &value, seal.as_deref());
    assert_eq!(
        store.take_sealed::<Grant>(&sealer),
        rejected(Check::Stale, "ticket")
    );
    assert_eq!(store.take_sealed::<Grant>(&sealer), Sealed::Missing);
    std::fs::remove_dir_all(&dir).ok();
}

/// A sealer of another alg over the same key file, as the Keychain's
/// would be, and one without a key.
struct OtherAlg(FileSealer);

impl Sealer for OtherAlg {
    fn seal(&self, domain: &str, payload: &[u8]) -> Option<Vec<u8>> {
        let mut seal = self.0.seal(domain, payload)?;
        seal[0] = 2;
        Some(seal)
    }
    fn check(&self, domain: &str, payload: &[u8], seal: &[u8]) -> Check {
        if seal.first() != Some(&2) {
            return Check::Forged;
        }
        let mut seal = seal.to_vec();
        seal[0] = FileSealer::ALG;
        self.0.check(domain, payload, &seal)
    }
    fn retire(&self, domain: &str) -> bool {
        self.0.retire(domain)
    }
}

#[test]
fn a_seal_of_another_alg_is_rejected_both_ways() {
    let dir = folder("alg");
    let store = Store::open(&dir, Some("t"));
    let file = FileSealer::open(&dir, Some("t"));
    let other = OtherAlg(FileSealer::open(&dir, Some("t")));
    assert!(store.put_sealed(&Grant("auto".into()), &file));
    assert_eq!(
        store.get_sealed::<Grant>(&other),
        rejected(Check::Forged, "auto")
    );
    assert!(store.put_sealed(&Grant("auto".into()), &other));
    assert_eq!(
        store.get_sealed::<Grant>(&other),
        Sealed::Good(Grant("auto".into()))
    );
    assert_eq!(
        store.get_sealed::<Grant>(&file),
        rejected(Check::Forged, "auto")
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn without_a_key_nothing_is_sealed_or_checked() {
    let dir = folder("no-key");
    let store = Store::open(&dir, Some("t"));
    let sealer = FileSealer::open(&dir, Some("t"));
    assert!(store.put_sealed(&Grant("ask".into()), &sealer));
    // A key folder that is a file: the key can't be read or made.
    let blocked = dir.join("blocked");
    std::fs::write(&blocked, b"").unwrap();
    let keyless = FileSealer::open(&blocked, Some("t"));
    assert_eq!(
        store.get_sealed::<Grant>(&keyless),
        rejected(Check::NoKey, "ask")
    );
    assert!(!store.put_sealed(&Grant("auto".into()), &keyless));
    assert_eq!(row(&dir).0, "ask");
    assert!(!keyless.retire("named:t/grant"));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_lost_key_forges_every_seal_and_instances_never_share_seals() {
    let dir = folder("lost");
    let store = Store::open(&dir, Some("t"));
    let sealer = FileSealer::open(&dir, Some("t"));
    assert!(store.put_sealed(&Grant("auto".into()), &sealer));
    let (value, _) = row(&dir);
    // Another instance's seal, copied in, is of another domain and key.
    let other = Store::open(&dir, Some("u"));
    let other_sealer = FileSealer::open(&dir, Some("u"));
    assert!(other.put_sealed(&Grant("auto".into()), &other_sealer));
    assert_ne!(sealer.path(), other_sealer.path());
    std::fs::remove_file(sealer.path()).unwrap();
    assert_eq!(
        store.get_sealed::<Grant>(&sealer),
        rejected(Check::Forged, &value)
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// A sealer whose key reads but whose counter can't be kept.
struct NoRetire(FileSealer);

impl Sealer for NoRetire {
    fn seal(&self, domain: &str, payload: &[u8]) -> Option<Vec<u8>> {
        self.0.seal(domain, payload)
    }
    fn check(&self, domain: &str, payload: &[u8], seal: &[u8]) -> Check {
        self.0.check(domain, payload, seal)
    }
    fn retire(&self, _domain: &str) -> bool {
        false
    }
}

#[test]
fn a_take_that_cannot_retire_is_never_good() {
    let dir = folder("no-retire");
    let store = Store::open(&dir, Some("t"));
    let sealer = NoRetire(FileSealer::open(&dir, Some("t")));
    assert!(store.put_sealed(&Grant("auto".into()), &sealer));
    assert_eq!(
        store.take_sealed::<Grant>(&sealer),
        rejected(Check::NoKey, "auto")
    );
    assert_eq!(store.get_sealed::<Grant>(&sealer), Sealed::Missing);
}

#[test]
fn a_take_and_a_put_at_once_never_retire_the_new_row() {
    let dir = folder("take-put");
    let store = Store::open(&dir, Some("t"));
    let sealer = FileSealer::open(&dir, Some("t"));
    for i in 0..40 {
        let old = Grant(format!("old-{i}"));
        let new = Grant(format!("new-{i}"));
        assert!(store.put_sealed(&old, &sealer));
        let (taken, put) = std::thread::scope(|s| {
            let take = s.spawn(|| store.take_sealed::<Grant>(&sealer));
            let put = s.spawn(|| store.put_sealed(&new, &sealer));
            (take.join().unwrap(), put.join().unwrap())
        });
        assert!(put);
        let left = store.get_sealed::<Grant>(&sealer);
        if taken == Sealed::Good(old.clone()) {
            // The take ran first: the new row stays good.
            assert_eq!(left, Sealed::Good(new.clone()), "round {i}");
        } else {
            // The put ran first: the take consumed the new row.
            assert_eq!(taken, Sealed::Good(new.clone()), "round {i}");
            assert_eq!(left, Sealed::Missing, "round {i}");
        }
        store.remove::<Grant>();
    }
}

#[derive(Debug, PartialEq, Eq, Clone)]
struct Other(String);

impl Record for Other {
    const KEY: &'static str = "other";
    const SCOPE: Scope = Scope::Instance;
    fn decode(text: &str) -> Option<Self> {
        Some(Self(text.into()))
    }
    fn encode(&self) -> String {
        self.0.clone()
    }
}

fn grant_row(dir: &std::path::Path) -> Option<(String, Option<Vec<u8>>)> {
    db(dir)
        .query_row(
            "SELECT value, seal FROM record WHERE key = 'grant'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .ok()
}

#[test]
fn retiring_a_sealed_record_removes_it_and_voids_every_copy() {
    let dir = folder("retire");
    let store = Store::open(&dir, Some("t"));
    let sealer = FileSealer::open(&dir, Some("t"));
    // Nothing to retire still retires the domain.
    assert!(store.retire_sealed::<Grant>(&sealer));
    assert!(store.put_sealed(&Grant("one".into()), &sealer));
    let (value, seal) = grant_row(&dir).expect("the record's row");
    assert!(store.retire_sealed::<Grant>(&sealer));
    assert_eq!(grant_row(&dir), None);
    assert_eq!(store.get_sealed::<Grant>(&sealer), Sealed::Missing);
    // A copy of the row put back is stale.
    put_row(&dir, &value, seal.as_deref());
    assert_eq!(
        store.take_sealed::<Grant>(&sealer),
        rejected(Check::Stale, &value)
    );
    // A record written after the retire is good again.
    assert!(store.put_sealed(&Grant("two".into()), &sealer));
    assert_eq!(
        store.take_sealed::<Grant>(&sealer),
        Sealed::Good(Grant("two".into()))
    );
    // Retiring leaves other records alone.
    assert!(store.put_sealed(&Other("auto".into()), &sealer));
    assert!(store.retire_sealed::<Grant>(&sealer));
    assert_eq!(
        store.get_sealed::<Other>(&sealer),
        Sealed::Good(Other("auto".into()))
    );
    // Without a key the row still goes, and the answer says it failed.
    assert!(store.put_sealed(&Grant("three".into()), &sealer));
    let blocked = dir.join("blocked");
    std::fs::write(&blocked, b"").unwrap();
    let keyless = FileSealer::open(&blocked, Some("t"));
    assert!(!store.retire_sealed::<Grant>(&keyless));
    assert_eq!(grant_row(&dir), None);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_put_that_cannot_write_can_still_void_the_old_seal() {
    let dir = folder("void");
    let store = Store::open(&dir, Some("t"));
    let sealer = FileSealer::open(&dir, Some("t"));
    assert!(store.put_sealed(&Grant("yolo".into()), &sealer));
    // Another process holds the write lock past the store's wait: the
    // downgrade can't be written, and the old row stays as it was.
    let holder = db(&dir);
    holder.execute_batch("BEGIN EXCLUSIVE").unwrap();
    assert!(!store.put_sealed(&Grant("ask".into()), &sealer));
    // Voiding needs no write lock, and the old row stops checking.
    assert!(store.void_seal::<Grant>(&sealer));
    holder.execute_batch("ROLLBACK").unwrap();
    drop(holder);
    assert_eq!(row(&dir).0, "yolo");
    let next = Store::open(&dir, Some("t"));
    let sealer = FileSealer::open(&dir, Some("t"));
    assert_eq!(
        next.get_sealed::<Grant>(&sealer),
        rejected(Check::Stale, "yolo")
    );
    // Once the database takes writes, the queued save lands and checks.
    assert!(next.put_sealed(&Grant("ask".into()), &sealer));
    assert_eq!(
        next.get_sealed::<Grant>(&sealer),
        Sealed::Good(Grant("ask".into()))
    );
}

#[test]
fn voiding_without_a_key_fails() {
    struct NoKey;
    impl Sealer for NoKey {
        fn seal(&self, _: &str, _: &[u8]) -> Option<Vec<u8>> {
            None
        }
        fn check(&self, _: &str, _: &[u8], _: &[u8]) -> Check {
            Check::NoKey
        }
        fn retire(&self, _: &str) -> bool {
            false
        }
    }
    let store = Store::open_in_memory();
    assert!(!store.void_seal::<Grant>(&NoKey));
}
