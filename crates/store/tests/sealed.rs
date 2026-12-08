//! Sealed records through the store's interface (ADR 0036): a good round
//! trip, a hand edit, a row from before seals, an older row put back, a
//! record taken once, a seal of another sealer, and a sealer without a key.

use agent_screen_store::{Check, FileSealer, Record, Scope, Sealed, Sealer, Store};
use rusqlite::Connection;
use std::path::PathBuf;

fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("as-sealed-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[derive(Debug, PartialEq, Eq, Clone)]
struct Grant(String);

impl Record for Grant {
    const KEY: &'static str = "grant";
    const SCOPE: Scope = Scope::Instance;
    fn decode(text: &str) -> Option<Self> {
        Some(Grant(text.into()))
    }
    fn encode(&self) -> String {
        self.0.clone()
    }
}

fn db(dir: &std::path::Path) -> Connection {
    Connection::open(dir.join("state-t.sqlite3")).unwrap()
}

fn row(dir: &std::path::Path) -> (String, Option<Vec<u8>>) {
    db(dir)
        .query_row(
            "SELECT value, seal FROM record WHERE key = 'grant'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
}

fn put_row(dir: &std::path::Path, value: &str, seal: Option<&[u8]>) {
    db(dir)
        .execute(
            "INSERT INTO record (key, value, seal, updated_ms) VALUES ('grant', ?1, ?2, 0)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, seal = excluded.seal",
            rusqlite::params![value, seal],
        )
        .unwrap();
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
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(sealer.path())
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    let _ = std::fs::remove_dir_all(&dir);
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
    let _ = std::fs::remove_dir_all(&dir);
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
    let _ = std::fs::remove_dir_all(&dir);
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
    let _ = std::fs::remove_dir_all(&dir);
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
    let _ = std::fs::remove_dir_all(&dir);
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
    let _ = std::fs::remove_dir_all(&dir);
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
    let _ = std::fs::remove_dir_all(&dir);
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
    let _ = std::fs::remove_dir_all(&dir);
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

fn ticket(issued_ms: u64) -> agent_screen_model::yolo_resume::Ticket {
    agent_screen_model::yolo_resume::Ticket {
        issued_ms,
        boot: "boot-a".into(),
        session: "session-a".into(),
        from_version: "0.9.0".into(),
        reason: agent_screen_model::yolo_resume::Reason::Update,
    }
}

fn ticket_row(dir: &std::path::Path) -> Option<(String, Option<Vec<u8>>)> {
    db(dir)
        .query_row(
            "SELECT value, seal FROM record WHERE key = 'yolo-resume'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .ok()
}

fn put_ticket_row(dir: &std::path::Path, value: &str, seal: Option<&[u8]>) {
    db(dir)
        .execute(
            "INSERT INTO record (key, value, seal, updated_ms) VALUES ('yolo-resume', ?1, ?2, 0)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, seal = excluded.seal",
            rusqlite::params![value, seal],
        )
        .unwrap();
}

#[test]
fn a_yolo_ticket_is_taken_once_and_a_copy_put_back_is_stale() {
    use agent_screen_model::yolo_resume::Ticket;
    let dir = folder("ticket-take");
    let store = Store::open(&dir, Some("t"));
    let sealer = FileSealer::open(&dir, Some("t"));
    assert_eq!(store.take_sealed::<Ticket>(&sealer), Sealed::Missing);
    let t = ticket(1_800_000_000_000);
    assert!(store.put_sealed(&t, &sealer));
    let (value, seal) = ticket_row(&dir).expect("the ticket's row");
    assert!(seal.is_some());
    assert_eq!(Ticket::from_json(&value), Some(t.clone()));
    // A new handle, as the next launch, reads it once.
    let next = Store::open(&dir, Some("t"));
    let next_sealer = FileSealer::open(&dir, Some("t"));
    assert_eq!(next.take_sealed::<Ticket>(&next_sealer), Sealed::Good(t));
    assert_eq!(ticket_row(&dir), None);
    assert_eq!(next.take_sealed::<Ticket>(&next_sealer), Sealed::Missing);
    // The row copied back before the launch replays as stale.
    put_ticket_row(&dir, &value, seal.as_deref());
    assert_eq!(
        next.take_sealed::<Ticket>(&next_sealer),
        Sealed::Rejected {
            why: Check::Stale,
            raw: value
        }
    );
    assert_eq!(ticket_row(&dir), None);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn retiring_a_yolo_ticket_removes_it_and_voids_every_copy() {
    use agent_screen_model::yolo_resume::Ticket;
    let dir = folder("ticket-retire");
    let store = Store::open(&dir, Some("t"));
    let sealer = FileSealer::open(&dir, Some("t"));
    // Nothing to retire still retires the domain.
    assert!(store.retire_sealed::<Ticket>(&sealer));
    assert!(store.put_sealed(&ticket(1), &sealer));
    let (value, seal) = ticket_row(&dir).expect("the ticket's row");
    assert!(store.retire_sealed::<Ticket>(&sealer));
    assert_eq!(ticket_row(&dir), None);
    assert_eq!(store.get_sealed::<Ticket>(&sealer), Sealed::Missing);
    put_ticket_row(&dir, &value, seal.as_deref());
    assert_eq!(
        store.take_sealed::<Ticket>(&sealer),
        Sealed::Rejected {
            why: Check::Stale,
            raw: value
        }
    );
    // A ticket written after the retire is good again.
    let fresh = ticket(2);
    assert!(store.put_sealed(&fresh, &sealer));
    assert_eq!(store.take_sealed::<Ticket>(&sealer), Sealed::Good(fresh));
    // Retiring leaves other records alone.
    assert!(store.put_sealed(&Grant("auto".into()), &sealer));
    assert!(store.retire_sealed::<Ticket>(&sealer));
    assert_eq!(
        store.get_sealed::<Grant>(&sealer),
        Sealed::Good(Grant("auto".into()))
    );
    // Without a key the row still goes, and the answer says it failed.
    assert!(store.put_sealed(&ticket(3), &sealer));
    let blocked = dir.join("blocked");
    std::fs::write(&blocked, b"").unwrap();
    let keyless = FileSealer::open(&blocked, Some("t"));
    assert!(!store.retire_sealed::<Ticket>(&keyless));
    assert_eq!(ticket_row(&dir), None);
    let _ = std::fs::remove_dir_all(&dir);
}
