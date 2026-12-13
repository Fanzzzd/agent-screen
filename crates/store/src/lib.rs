//! Agent Screen's saved state (ADR 0035): one SQLite database per instance,
//! `state.sqlite3` for the user's own app and `state-<instance>.sqlite3`
//! for a named one, and one for the Mac, `machine.sqlite3`, in the state
//! folder. Each holds records by key, a value of text each.
//!
//! A caller names a record by its type (`Record`) and gets, puts or
//! updates it. `update` holds the database's write lock from the read
//! through the write, across processes, so two instances never write back
//! what the other replaced.
//!
//! The store never fails its caller: a record it can't read is `None`, a
//! write it can't make returns false, and an `update` it can't run gets
//! the record's default and drops the write. A database that is corrupt is
//! set aside as `*.corrupt-<unix>` and made anew from the JSON files the
//! app kept before, except the records that grant agents permissions; one
//! that can't be made at all lives in memory for this launch
//! (`Health::Volatile`).
//!
//! A record only the app may write, such as the Autonomy Mode, is sealed
//! (`put_sealed`, `get_sealed`, `take_sealed`; ADR 0036): its row carries
//! a seal a `Sealer` makes, and a row whose seal doesn't check reads as
//! `Sealed::Rejected`.
//!
//! The JSON files of earlier versions are imported verbatim, once, when a
//! database is made, and left on disk: a downgraded app still finds them,
//! and the store never reads them again.

#![forbid(unsafe_code)]

mod dump;
mod later;
mod migration;
mod part;
pub mod records;
pub mod seal;

pub use dump::{Dump, Row, ScopeDump};
pub use migration::VERSION;
pub use seal::{Check, FileSealer, Sealed, Sealer};

use rusqlite::TransactionBehavior;
use std::cell::Cell;
use std::path::Path;

use later::Later;
use part::{Part, read, read_sealed, write};

/// `machine.sqlite3.identities.lock`: shared by each identity not saved
/// yet, exclusive around a ColorSync reclaim.
const IDENTITIES_LOCK: &str = "identities";
/// `machine.sqlite3.identities-turn.lock`, taken alone for a moment by
/// whoever waits for the identities lock, so neither a hold nor a reclaim
/// waits forever behind a stream of the other.
const IDENTITIES_TURN: &str = "identities-turn";
/// How many times `update_later_holding` tries its write on the store's
/// thread: each waits up to 5 s for another process's write lock.
const HOLDING_TRIES: usize = 6;
/// How often it tries again after those, on a thread of its own.
const HOLDING_PAUSE: std::time::Duration = std::time::Duration::from_secs(30);

/// A `flock` on the machine's identities lock (`Store::hold_identity`,
/// `Store::reclaim_identities`), let go when it drops. Empty for a store
/// in memory.
#[derive(Debug)]
#[must_use = "the lock is let go when this drops"]
pub struct IdentityLock {
    file: Option<std::sync::Arc<std::fs::File>>,
}

impl IdentityLock {
    /// The same lock, held until every share drops: for a display's
    /// identity write, from the hold its creation took. Never waits.
    pub fn share(&self) -> IdentityLock {
        IdentityLock {
            file: self.file.clone(),
        }
    }
}

/// Writes `update_later_holding` hasn't saved yet, and a wait for them.
#[derive(Default)]
struct Holding(std::sync::Arc<(std::sync::Mutex<usize>, std::sync::Condvar)>);

/// One of them, counted until it drops.
struct Held(std::sync::Arc<(std::sync::Mutex<usize>, std::sync::Condvar)>);

impl Holding {
    fn add(&self) -> Held {
        *self.0.0.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        Held(self.0.clone())
    }

    fn settle(&self, within: std::time::Duration) -> bool {
        let deadline = std::time::Instant::now() + within;
        let (count, done) = &*self.0;
        let mut count = count.lock().unwrap_or_else(|e| e.into_inner());
        while *count > 0 {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return false;
            }
            count = done
                .wait_timeout(count, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        true
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        let (count, done) = &*self.0;
        let mut count = count.lock().unwrap_or_else(|e| e.into_inner());
        *count = count.saturating_sub(1);
        done.notify_all();
    }
}

/// Which database a record lives in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// This instance's: `state-<instance>.sqlite3`, `state.sqlite3` for
    /// the user's own app, as `control-<instance>.sock` and `control.sock`.
    /// The e2e instance never writes the user's.
    Instance,
    /// Every instance's: `machine.sqlite3`, for what WindowServer and
    /// ColorSync keep for the whole Mac.
    Machine,
}

impl Scope {
    pub fn as_str(self) -> &'static str {
        match self {
            Scope::Instance => "instance",
            Scope::Machine => "machine",
        }
    }
}

/// A record the store keeps under `KEY` in `SCOPE`'s database.
pub trait Record: Sized {
    /// `[a-z0-9-]+`, unique per scope.
    const KEY: &'static str;
    const SCOPE: Scope;
    /// The record in `text`; None when it can't be read.
    fn decode(text: &str) -> Option<Self>;
    fn encode(&self) -> String;
}

/// How a database is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Health {
    /// No database yet: nothing was ever saved, or `dump` found no file.
    Missing,
    Ok,
    /// It was corrupt: set aside and made anew from the legacy files.
    Recovered,
    /// Neither could be used: kept in memory, lost when the app quits.
    Volatile,
    /// `dump` couldn't read it.
    Unreadable,
}

impl Health {
    pub fn as_str(self) -> &'static str {
        match self {
            Health::Missing => "missing",
            Health::Ok => "ok",
            Health::Recovered => "recovered",
            Health::Volatile => "volatile",
            Health::Unreadable => "unreadable",
        }
    }
}

/// A record `try_get` couldn't read or decode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unreadable;

/// The app's state, in two SQLite databases opened on first use.
pub struct Store {
    instance: Part,
    machine: Part,
    /// `seal::instance_label`, the first half of each seal's domain.
    label: String,
    /// The writes `update_later` queued.
    later: Later,
    /// The writes `update_later_holding` hasn't saved yet.
    holding: Holding,
}

thread_local! {
    /// Whether this thread runs an `update` job, which must not use the
    /// store: it holds the write lock.
    static IN_JOB: Cell<bool> = const { Cell::new(false) };
}

struct InJob;

impl InJob {
    fn enter() -> InJob {
        IN_JOB.with(|f| f.set(true));
        InJob
    }
}

impl Drop for InJob {
    fn drop(&mut self) {
        IN_JOB.with(|f| f.set(false));
    }
}

fn not_in_job() {
    debug_assert!(
        !IN_JOB.with(Cell::get),
        "an update job used the store it is updating"
    );
}

fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

impl Store {
    /// The databases for `instance` (None for the user's own app) in
    /// `dir`. Opens nothing yet, so it never fails. An instance named
    /// `default` is not the user's app: it has its own database, as it has
    /// its own socket.
    pub fn open(dir: &Path, instance: Option<&str>) -> Store {
        let name = match instance {
            Some(instance) => format!("state-{instance}.sqlite3"),
            None => "state.sqlite3".to_string(),
        };
        Store {
            instance: Part::disk(Scope::Instance, dir, dir.join(name), instance),
            machine: Part::disk(Scope::Machine, dir, dir.join("machine.sqlite3"), instance),
            label: seal::instance_label(instance),
            later: Later::default(),
            holding: Holding::default(),
        }
    }

    /// Databases in memory, for tests.
    pub fn open_in_memory() -> Store {
        Store {
            instance: Part::memory(Scope::Instance),
            machine: Part::memory(Scope::Machine),
            label: "memory".into(),
            later: Later::default(),
            holding: Holding::default(),
        }
    }

    fn part(&self, scope: Scope) -> &Part {
        match scope {
            Scope::Instance => &self.instance,
            Scope::Machine => &self.machine,
        }
    }

    /// The record; None without one, or when it can't be read.
    pub fn get<R: Record>(&self) -> Option<R> {
        not_in_job();
        debug_assert!(valid_key(R::KEY), "bad key {}", R::KEY);
        let text = self.part(R::SCOPE).read(R::KEY)?;
        R::decode(&text)
    }

    /// The record, telling one never saved (`Ok(None)`) from one that
    /// can't be read now or can't be decoded (`Err`), which a caller
    /// keeping a copy in memory must not take for empty.
    pub fn try_get<R: Record>(&self) -> Result<Option<R>, Unreadable> {
        not_in_job();
        debug_assert!(valid_key(R::KEY), "bad key {}", R::KEY);
        match self.part(R::SCOPE).read_known(R::KEY) {
            part::Found::Unreadable => Err(Unreadable),
            part::Found::Missing => Ok(None),
            part::Found::Row(text) => R::decode(&text).map(Some).ok_or(Unreadable),
        }
    }

    /// Replace the record. False when it couldn't be written, or was
    /// written only in memory because the file on disk can't be used
    /// (`Health::Volatile`): the caller then keeps it to save again.
    pub fn put<R: Record>(&self, record: &R) -> bool {
        not_in_job();
        debug_assert!(valid_key(R::KEY), "bad key {}", R::KEY);
        let value = record.encode();
        self.part(R::SCOPE)
            .with_durable(R::KEY, |conn| {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                write(&tx, R::KEY, &value, None)?;
                tx.commit()
            })
            .is_some()
    }

    /// The seal domain of `R` in this store: the instance and the key.
    fn domain<R: Record>(&self) -> String {
        format!("{}/{}", self.label, R::KEY)
    }

    /// The sealed record: `Good` only when its seal checks with `sealer`.
    /// A record that can't be read now is `Missing`.
    pub fn get_sealed<R: Record>(&self, sealer: &dyn Sealer) -> Sealed<R> {
        not_in_job();
        debug_assert!(valid_key(R::KEY), "bad key {}", R::KEY);
        let Some((text, seal)) = self.part(R::SCOPE).read_sealed(R::KEY) else {
            return Sealed::Missing;
        };
        self.judge(sealer, text, seal)
    }

    fn judge<R: Record>(
        &self,
        sealer: &dyn Sealer,
        text: String,
        seal: Option<Vec<u8>>,
    ) -> Sealed<R> {
        let why = match seal {
            None => Check::Unsealed,
            Some(seal) => sealer.check(&self.domain::<R>(), text.as_bytes(), &seal),
        };
        match why {
            Check::Good => match R::decode(&text) {
                Some(record) => Sealed::Good(record),
                None => {
                    log::warn!("store: sealed {} can't be read", R::KEY);
                    Sealed::Missing
                }
            },
            why => Sealed::Rejected { why, raw: text },
        }
    }

    /// Replace the record with a sealed one. The seal is made under the
    /// database's write lock, its counter kept before the row is written,
    /// and the value and seal land in one transaction. False when the
    /// sealer has no key, which writes nothing, or as `put`.
    pub fn put_sealed<R: Record>(&self, record: &R, sealer: &dyn Sealer) -> bool {
        not_in_job();
        debug_assert!(valid_key(R::KEY), "bad key {}", R::KEY);
        let value = record.encode();
        let domain = self.domain::<R>();
        self.part(R::SCOPE)
            .with_durable(R::KEY, |conn| {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let Some(seal) = sealer.seal(&domain, value.as_bytes()) else {
                    log::warn!("store: no key to seal {}; nothing written", R::KEY);
                    return Ok(false);
                };
                write(&tx, R::KEY, &value, Some(&seal))?;
                tx.commit()?;
                Ok(true)
            })
            .unwrap_or(false)
    }

    /// Read and remove the sealed record, at most once. One `BEGIN
    /// IMMEDIATE` transaction holds the database's write lock while the
    /// row is read, deleted, checked and its domain retired, so no
    /// `put_sealed` lands between them. A record whose domain couldn't be
    /// retired, or whose removal didn't commit, never reads `Good`: the
    /// same row put back would check again.
    pub fn take_sealed<R: Record>(&self, sealer: &dyn Sealer) -> Sealed<R> {
        not_in_job();
        debug_assert!(valid_key(R::KEY), "bad key {}", R::KEY);
        let domain = self.domain::<R>();
        let taken = self.part(R::SCOPE).with_durable(R::KEY, |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let Some((text, seal)) = read_sealed(&tx, R::KEY)? else {
                return Ok(Sealed::Missing);
            };
            tx.execute("DELETE FROM record WHERE key = ?1", [R::KEY])?;
            let sealed = self.judge(sealer, text.clone(), seal);
            let retired = sealer.retire(&domain);
            if !retired {
                log::warn!("store: couldn't retire {}", R::KEY);
            }
            let sealed = match sealed {
                Sealed::Good(_) if !retired => Sealed::Rejected {
                    why: Check::NoKey,
                    raw: text,
                },
                sealed => sealed,
            };
            tx.commit()?;
            Ok(sealed)
        });
        taken.unwrap_or(Sealed::Missing)
    }

    /// Remove the sealed record and retire its domain, in one `BEGIN
    /// IMMEDIATE` transaction, so no seal made earlier checks again, even
    /// on a copy of the row put back, and no `put_sealed` or `take_sealed`
    /// lands between them. False when the row couldn't be removed or the
    /// domain couldn't be retired.
    pub fn retire_sealed<R: Record>(&self, sealer: &dyn Sealer) -> bool {
        not_in_job();
        debug_assert!(valid_key(R::KEY), "bad key {}", R::KEY);
        let domain = self.domain::<R>();
        self.part(R::SCOPE)
            .with_durable(R::KEY, |conn| {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                tx.execute("DELETE FROM record WHERE key = ?1", [R::KEY])?;
                let retired = sealer.retire(&domain);
                if !retired {
                    log::warn!("store: couldn't retire {}", R::KEY);
                }
                tx.commit()?;
                Ok(retired)
            })
            // Never retire outside the write lock: a writer that got it
            // meanwhile may have sealed a newer record, which a retire now
            // would invalidate. The caller tries again.
            .unwrap_or(false)
    }

    /// Retire `R`'s seal domain without the database: every seal made
    /// so far, the row on disk and any copy of it, stops checking `Good`.
    /// Only for failing closed when `put_sealed` of a setting that takes
    /// power away failed, as when another process holds the write lock
    /// past its wait or the database fell back to memory: the row it
    /// should have replaced must not load again. It takes no write lock,
    /// so it may void a newer row another process sealed meanwhile, which
    /// then loads as rejected too. The caller keeps its save queued and
    /// writes it once the database takes writes. False when the domain
    /// couldn't be retired.
    pub fn void_seal<R: Record>(&self, sealer: &dyn Sealer) -> bool {
        debug_assert!(valid_key(R::KEY), "bad key {}", R::KEY);
        let retired = sealer.retire(&self.domain::<R>());
        if !retired {
            log::warn!("store: couldn't void the seal of {}", R::KEY);
        }
        retired
    }

    /// Remove the record. False when it couldn't be removed.
    pub fn remove<R: Record>(&self) -> bool {
        not_in_job();
        debug_assert!(valid_key(R::KEY), "bad key {}", R::KEY);
        self.part(R::SCOPE)
            .with_durable(R::KEY, |conn| {
                conn.execute("DELETE FROM record WHERE key = ?1", [R::KEY])
            })
            .is_some()
    }

    /// Run `job` on the record, its default without one, holding the
    /// database's write lock, across processes, until the record `job`
    /// returns is written. None writes nothing. `job` must not use the
    /// store. When the store can't be used, `job` gets the default and
    /// what it returns is not written.
    pub fn update<R: Record + Default, T>(&self, job: impl FnOnce(R) -> (T, Option<R>)) -> T {
        not_in_job();
        debug_assert!(valid_key(R::KEY), "bad key {}", R::KEY);
        let mut job = Some(job);
        let mut out = None;
        self.part(R::SCOPE).with(R::KEY, |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let record = read(&tx, R::KEY)?
                .and_then(|text| R::decode(&text))
                .unwrap_or_default();
            let (value, record) = {
                let _in_job = InJob::enter();
                (job.take().expect("runs once"))(record)
            };
            out = Some(value);
            if let Some(record) = record {
                write(&tx, R::KEY, &record.encode(), None)?;
            }
            tx.commit()
        });
        match (out, job) {
            (Some(out), _) => out,
            (None, Some(job)) => {
                let _in_job = InJob::enter();
                job(R::default()).0
            }
            (None, None) => unreachable!("the job ran without an answer"),
        }
    }

    /// `update`, on the store's own thread, after every write queued
    /// before it: the caller never waits, neither for another process's
    /// write lock nor for the disk. For a caller that mustn't block, such
    /// as the main thread. A reader that needs the write first calls
    /// `settle`.
    pub fn update_later<R: Record + Default + 'static>(
        &'static self,
        job: impl FnOnce(R) -> Option<R> + Send + 'static,
    ) {
        not_in_job();
        self.later
            .push(Box::new(move || self.update(|record| ((), job(record)))));
    }

    /// `update_later`, keeping `hold` until the write is in the file the
    /// next launch and every other instance read: an `IdentityLock` from
    /// `hold_identity` holds reclaim back until the identity is saved. A
    /// write that fails, such as one that waited out another process's
    /// write lock, runs again, `job` on the record read then, up to
    /// `HOLDING_TRIES` times on the store's thread, then every
    /// `HOLDING_PAUSE` on a thread of its own, still holding, until it is
    /// saved or the app quits. A database living in memory saves nothing,
    /// so its hold stays.
    pub fn update_later_holding<R: Record + Default + 'static, H: Send + 'static>(
        &'static self,
        hold: H,
        job: impl FnMut(R) -> Option<R> + Send + 'static,
    ) {
        self.save_holding(hold, job, HOLDING_TRIES, HOLDING_PAUSE);
    }

    fn save_holding<R: Record + Default + 'static, H: Send + 'static>(
        &'static self,
        hold: H,
        mut job: impl FnMut(R) -> Option<R> + Send + 'static,
        tries: usize,
        pause: std::time::Duration,
    ) {
        not_in_job();
        let held = self.holding.add();
        self.later.push(Box::new(move || {
            if (0..tries).any(|_| self.try_update(&mut job)) {
                drop((hold, held));
                return;
            }
            log::warn!("store: {} not saved; trying again, still holding", R::KEY);
            // Taken by the retry thread, or back here when there is none,
            // so the hold never goes unsaved.
            type Retry = Box<dyn FnOnce() + Send>;
            let retry: Retry = Box::new(move || {
                while !self.try_update(&mut job) {
                    std::thread::sleep(pause);
                }
                log::info!("store: {} saved at last", R::KEY);
                drop((hold, held));
            });
            let slot = std::sync::Arc::new(std::sync::Mutex::new(Some(retry)));
            let theirs = slot.clone();
            let spawned = std::thread::Builder::new()
                .name("store-retry".into())
                .spawn(move || {
                    let retry = theirs.lock().unwrap_or_else(|e| e.into_inner()).take();
                    if let Some(retry) = retry {
                        retry();
                    }
                });
            if let Err(error) = spawned {
                log::warn!("store: no retry thread ({error}); retrying here");
                let retry = slot.lock().unwrap_or_else(|e| e.into_inner()).take();
                if let Some(retry) = retry {
                    retry();
                }
            }
        }));
    }

    /// One `update` of `job`: whether it committed to a file every
    /// process reads.
    fn try_update<R: Record + Default>(&self, job: &mut impl FnMut(R) -> Option<R>) -> bool {
        debug_assert!(valid_key(R::KEY), "bad key {}", R::KEY);
        let part = self.part(R::SCOPE);
        part.shared()
            && part
                .with_durable(R::KEY, |conn| {
                    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                    // A record that doesn't decode stays as it is: written
                    // over, every entry but this one would be lost.
                    let record = match read(&tx, R::KEY)? {
                        None => R::default(),
                        // Logged by `with_durable` as an invalid query.
                        Some(text) => R::decode(&text).ok_or(rusqlite::Error::InvalidQuery)?,
                    };
                    let record = {
                        let _in_job = InJob::enter();
                        job(record)
                    };
                    if let Some(record) = record {
                        write(&tx, R::KEY, &record.encode(), None)?;
                    }
                    tx.commit()
                })
                .is_some()
    }

    /// The record from the machine's database when every instance reads
    /// the same one: `Err` when it can't be read or the database lives in
    /// memory for this launch, so another instance's entries are missing.
    pub fn get_shared<R: Record>(&self) -> Result<Option<R>, Unreadable> {
        debug_assert!(R::SCOPE == Scope::Machine);
        let found = self.try_get::<R>()?;
        if self.part(R::SCOPE).shared() {
            Ok(found)
        } else {
            Err(Unreadable)
        }
    }

    /// Wait until every write `update_later` queued so far is done, at
    /// most `within`. False when some still wait.
    pub fn settle(&self, within: std::time::Duration) -> bool {
        self.later.settle(within)
    }

    /// Wait until every write `update_later_holding` took is saved, its
    /// retries included, at most `within`: at quit, so a hold isn't let
    /// go with the process while its identity is unsaved. False when some
    /// still wait.
    pub fn settle_holds(&self, within: std::time::Duration) -> bool {
        self.holding.settle(within)
    }

    /// Hold every instance's ColorSync reclaim back until the hold drops
    /// (ADR 0009): taken before a display whose identity reclaim keeps
    /// comes online, and dropped once that identity is in `identities`.
    /// Waits up to `within` for a reclaim that runs now. None when it
    /// can't be had.
    pub fn hold_identity(&self, within: std::time::Duration) -> Option<IdentityLock> {
        self.identity_lock(part::Lock::Shared, within)
    }

    /// Wait up to `within` until no instance holds an identity it hasn't
    /// saved, then keep any from taking a hold until this drops: a
    /// ColorSync reclaim reads `identities` and runs the helper under it.
    /// None when a hold outlasts `within`.
    pub fn reclaim_identities(&self, within: std::time::Duration) -> Option<IdentityLock> {
        self.identity_lock(part::Lock::Exclusive, within)
    }

    fn identity_lock(&self, lock: part::Lock, within: std::time::Duration) -> Option<IdentityLock> {
        let deadline = std::time::Instant::now() + within;
        let left = || deadline.saturating_duration_since(std::time::Instant::now());
        // Whoever holds the turn is next: a reclaim waiting for holds to
        // go keeps new ones out, and a display waiting for a reclaim keeps
        // the next reclaim out. Let go once the lock is had.
        let _turn = match self
            .machine
            .side_lock(IDENTITIES_TURN, part::Lock::Exclusive, left())
        {
            Ok(turn) => turn,
            Err(error) => {
                log::warn!("store: no identities turn: {error:?}");
                return None;
            }
        };
        match self.machine.side_lock(IDENTITIES_LOCK, lock, left()) {
            Ok(file) => Some(IdentityLock {
                file: file.map(std::sync::Arc::new),
            }),
            Err(error) => {
                log::warn!("store: no {lock:?} identities lock: {error:?}");
                None
            }
        }
    }

    /// Every record in both databases, and their health. Opens a database
    /// not opened yet read-only: never creates or migrates one.
    pub fn dump(&self) -> Dump {
        not_in_job();
        Dump {
            scopes: vec![self.instance.dump(), self.machine.dump()],
        }
    }
}

#[cfg(test)]
mod tests;
