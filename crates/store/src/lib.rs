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
//! A record the store can't read is `None`, a failed `put` returns false,
//! and a failed `update` returns an error. A database that is corrupt is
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
pub use seal::{Check, FileSealer, Sealed, Sealer};

use rusqlite::TransactionBehavior;
use std::cell::Cell;
use std::path::Path;

use later::Later;
use part::{Part, read, read_sealed, write};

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
            Self::Instance => "instance",
            Self::Machine => "machine",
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
            Self::Missing => "missing",
            Self::Ok => "ok",
            Self::Recovered => "recovered",
            Self::Volatile => "volatile",
            Self::Unreadable => "unreadable",
        }
    }
}

/// A record `try_get` couldn't read or decode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unreadable;

/// An update that couldn't be saved for the next launch.
#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    #[error("update transaction failed: {0}")]
    Transaction(#[from] rusqlite::Error),
    #[error("update saved in memory only")]
    Volatile,
}

/// The app's state, in two SQLite databases opened on first use.
pub struct Store {
    instance: Part,
    machine: Part,
    /// `seal::instance_label`, the first half of each seal's domain.
    label: String,
    /// The writes `update_later` queued.
    later: Later,
}

thread_local! {
    /// Whether this thread runs an `update` job, which must not use the
    /// store: it holds the write lock.
    static IN_JOB: Cell<bool> = const { Cell::new(false) };
}

struct InJob;

impl InJob {
    fn enter() -> Self {
        IN_JOB.with(|f| f.set(true));
        Self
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
    pub fn open(dir: &Path, instance: Option<&str>) -> Self {
        let name = match instance {
            Some(instance) => format!("state-{instance}.sqlite3"),
            None => "state.sqlite3".to_string(),
        };
        Self {
            instance: Part::disk(Scope::Instance, dir, dir.join(name), instance),
            machine: Part::disk(Scope::Machine, dir, dir.join("machine.sqlite3"), instance),
            label: seal::instance_label(instance),
            later: Later::default(),
        }
    }

    /// Databases in memory, for tests.
    pub fn open_in_memory() -> Self {
        Self {
            instance: Part::memory(Scope::Instance),
            machine: Part::memory(Scope::Machine),
            label: "memory".into(),
            later: Later::default(),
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
            Check::Good => {
                if let Some(record) = R::decode(&text) {
                    Sealed::Good(record)
                } else {
                    tracing::warn!("store: sealed {} can't be read", R::KEY);
                    Sealed::Missing
                }
            }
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
                    tracing::warn!("store: no key to seal {}; nothing written", R::KEY);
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
                tracing::warn!("store: couldn't retire {}", R::KEY);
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
                    tracing::warn!("store: couldn't retire {}", R::KEY);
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
            tracing::warn!("store: couldn't void the seal of {}", R::KEY);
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
    /// store. Return its answer only after commit. A write to a volatile
    /// database takes effect for this launch but returns `UpdateError::Volatile`.
    pub fn update<R: Record + Default, T>(
        &self,
        job: impl FnOnce(R) -> (T, Option<R>),
    ) -> Result<T, UpdateError> {
        not_in_job();
        debug_assert!(valid_key(R::KEY), "bad key {}", R::KEY);
        let ((value, wrote), health) = self.part(R::SCOPE).with(R::KEY, |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let record = read(&tx, R::KEY)?
                .and_then(|text| R::decode(&text))
                .unwrap_or_default();
            let (value, record) = {
                let _in_job = InJob::enter();
                job(record)
            };
            let wrote = record.is_some();
            if let Some(record) = record {
                write(&tx, R::KEY, &record.encode(), None)?;
            }
            tx.commit()?;
            Ok((value, wrote))
        })?;
        if wrote && health == Health::Volatile {
            return Err(UpdateError::Volatile);
        }
        Ok(value)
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
        self.later.push(Box::new(move || {
            if let Err(error) = self.update(|record| ((), job(record))) {
                tracing::warn!("store: queued {}: {error}", R::KEY);
            }
        }));
    }

    /// Wait until every write `update_later` queued so far is done, at
    /// most `within`. False when some still wait.
    pub fn settle(&self, within: std::time::Duration) -> bool {
        self.later.settle(within)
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
