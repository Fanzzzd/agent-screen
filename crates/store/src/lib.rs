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

pub mod records;
pub mod seal;

pub use seal::{Check, FileSealer, Sealed, Sealer};

use rusqlite::{Connection, ErrorCode, OpenFlags, OptionalExtension, TransactionBehavior};
use serde_json::{Value, json};
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock, TryLockError};
use std::time::{Duration, Instant};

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

/// One record as the database holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub key: String,
    pub value: String,
    pub sealed: bool,
    pub updated_ms: i64,
}

/// One database, for `dump`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScopeDump {
    pub scope: Scope,
    /// None in memory.
    pub path: Option<PathBuf>,
    pub health: Health,
    pub version: Option<i64>,
    pub rows: Vec<Row>,
}

/// Every record of both databases, and how each database is doing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dump {
    pub scopes: Vec<ScopeDump>,
}

impl Dump {
    /// The worst of the databases' health.
    pub fn health(&self) -> Health {
        let rank = |h: Health| match h {
            Health::Missing => 0,
            Health::Ok => 1,
            Health::Recovered => 2,
            Health::Unreadable => 3,
            Health::Volatile => 4,
        };
        self.scopes
            .iter()
            .map(|s| s.health)
            .max_by_key(|&h| rank(h))
            .unwrap_or(Health::Missing)
    }

    /// Values that are JSON show as JSON; any other text as a string.
    pub fn to_json(&self) -> Value {
        json!({
            "health": self.health().as_str(),
            "scopes": self.scopes.iter().map(|s| json!({
                "scope": s.scope.as_str(),
                "path": s.path.as_ref().map(|p| p.display().to_string()),
                "health": s.health.as_str(),
                "version": s.version,
                "rows": s.rows.iter().map(|r| json!({
                    "key": r.key,
                    "value": serde_json::from_str::<Value>(&r.value)
                        .unwrap_or_else(|_| Value::String(r.value.clone())),
                    "sealed": r.sealed,
                    "updatedMs": r.updated_ms,
                })).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
        })
    }
}

/// The schema this version writes. Later versions only add to it, so an
/// older app reads a newer database.
pub const VERSION: i64 = 1;

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS record (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL,
    seal BLOB,
    updated_ms INTEGER NOT NULL
) WITHOUT ROWID;";

/// How long a write waits for another process's, once the database is
/// open.
const BUSY: Duration = Duration::from_millis(5000);
/// How long one try at opening a database waits for another process's
/// lock, and how long all tries at it take at most.
const OPEN_BUSY: Duration = Duration::from_millis(200);
const OPEN_DEADLINE: Duration = Duration::from_millis(2000);
/// How long a process waits for another to finish setting a corrupt
/// database aside and making it anew.
const RECOVER_WAIT: Duration = Duration::from_millis(5000);

/// The app's state, in two SQLite databases opened on first use.
pub struct Store {
    instance: Part,
    machine: Part,
    /// `seal::instance_label`, the first half of each seal's domain.
    label: String,
}

struct Part {
    scope: Scope,
    place: Place,
    /// The connection that writes, and reads what can't be read beside it.
    open: Mutex<Option<Opened>>,
    /// A second connection, for `get`: in WAL a reader never waits for a
    /// writer, so a read never waits behind a write that waits seconds for
    /// another process's lock (#427). None until first used.
    reader: Mutex<Option<Connection>>,
    /// Set once the database is open: the file `reader` opens, or None
    /// when there is none (in memory), so reads share `open`.
    reads: OnceLock<Option<PathBuf>>,
}

enum Place {
    Disk { path: PathBuf, legacy: Vec<Legacy> },
    Memory,
}

struct Opened {
    conn: Connection,
    health: Health,
}

/// A JSON file of an earlier version, imported once into `key`.
#[derive(Clone, Debug)]
struct Legacy {
    key: &'static str,
    path: PathBuf,
    /// The file's being there is the record, as `{}`.
    presence: bool,
    /// The record grants agents permissions (the Autonomy Mode). It is
    /// imported only into a database made for the first time, never into
    /// one made again after corruption or kept in memory beside one that
    /// exists: a stale file must not bring back what the user revoked.
    grants: bool,
    /// A bare JSON list is kept as `{"savedMs": <file's mtime>,
    /// "displays": <list>}`, so the ledger keeps the time that tells a
    /// ledger from before the Mac booted.
    stamp: bool,
}

/// Where earlier versions kept each record, by scope, for `instance`.
/// Some files had no suffix for the user's own app (`ledger.json`); the
/// others were named `default` for it (`autonomy-default.json`). Those are
/// the user's app's, so an instance named `default` imports only the files
/// that were its own alone (`ledger-default.json`).
fn legacy_files(dir: &Path, scope: Scope, instance: Option<&str>) -> Vec<Legacy> {
    // macOS folders ignore case: `Default` names the same files.
    let named = |stem: &str, ext: &str| match instance {
        Some(i) if i.eq_ignore_ascii_case("default") => None,
        Some(i) => Some(format!("{stem}-{i}{ext}")),
        None => Some(format!("{stem}-default{ext}")),
    };
    let bare = |stem: &str| match instance {
        Some(i) => format!("{stem}-{i}.json"),
        None => format!("{stem}.json"),
    };
    let files: Vec<(&'static str, Option<String>, bool)> = match scope {
        Scope::Instance => vec![
            ("autonomy", named("autonomy", ".json"), false),
            ("transit", named("transit", ".json"), false),
            ("reports", named("reports", ".json"), false),
            ("update-channel", named("update-channel", ".json"), false),
            ("update-told", named("update", ".json"), false),
            (
                "dismissed-phones",
                named("dismissed-phones", ".json"),
                false,
            ),
            ("spaces-noticed", named("spaces-noticed", ""), true),
            ("desktop-picture", named("desktop-picture", ".txt"), false),
            ("serials", Some(bare("serials")), false),
            ("bad-units", Some(bare("bad-units")), false),
            ("mirrors", Some(bare("mirrors")), false),
            ("ledger", Some(bare("ledger")), false),
        ],
        Scope::Machine => vec![
            ("arrangements", Some("arrangements.json".into()), false),
            ("identities", Some("identities.json".into()), false),
        ],
    };
    files
        .into_iter()
        .filter_map(|(key, name, presence)| {
            Some(Legacy {
                key,
                path: dir.join(name?),
                presence,
                grants: key == "autonomy",
                stamp: key == "ledger",
            })
        })
        .collect()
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

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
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
        let part = |scope, path: PathBuf| Part {
            scope,
            place: Place::Disk {
                path,
                legacy: legacy_files(dir, scope, instance),
            },
            open: Mutex::new(None),
            reader: Mutex::new(None),
            reads: OnceLock::new(),
        };
        Store {
            instance: part(Scope::Instance, dir.join(name)),
            machine: part(Scope::Machine, dir.join("machine.sqlite3")),
            label: seal::instance_label(instance),
        }
    }

    /// Databases in memory, for tests.
    pub fn open_in_memory() -> Store {
        let part = |scope| Part {
            scope,
            place: Place::Memory,
            open: Mutex::new(None),
            reader: Mutex::new(None),
            reads: OnceLock::new(),
        };
        Store {
            instance: part(Scope::Instance),
            machine: part(Scope::Machine),
            label: "memory".into(),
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

    /// Every record in both databases, and their health. Opens a database
    /// not opened yet read-only: never creates or migrates one.
    pub fn dump(&self) -> Dump {
        not_in_job();
        Dump {
            scopes: vec![self.instance.dump(), self.machine.dump()],
        }
    }
}

impl Part {
    fn lock(&self) -> MutexGuard<'_, Option<Opened>> {
        self.open.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Run `job` on the open database, opening it first. None, logged,
    /// when it fails.
    fn with<T>(
        &self,
        key: &str,
        job: impl FnOnce(&mut Connection) -> rusqlite::Result<T>,
    ) -> Option<T> {
        let mut open = self.lock();
        self.run(&mut open, key, job)
    }

    /// `with`, Some only when the change is where the next launch reads
    /// it: a file that fell back to memory (`Health::Volatile`) takes it for
    /// this launch, but answers None.
    fn with_durable<T>(
        &self,
        key: &str,
        job: impl FnOnce(&mut Connection) -> rusqlite::Result<T>,
    ) -> Option<T> {
        let mut open = self.lock();
        let done = self.run(&mut open, key, job)?;
        open.as_ref()
            .is_some_and(|o| o.health != Health::Volatile)
            .then_some(done)
    }

    /// `with`, on the connection `open` guards.
    fn run<T>(
        &self,
        open: &mut Option<Opened>,
        key: &str,
        job: impl FnOnce(&mut Connection) -> rusqlite::Result<T>,
    ) -> Option<T> {
        let opened = open.get_or_insert_with(|| self.open());
        let _ = self.reads.set(match (&self.place, opened.health) {
            (Place::Disk { path, .. }, Health::Ok | Health::Recovered) => Some(path.clone()),
            _ => None,
        });
        match job(&mut opened.conn) {
            Ok(out) => Some(out),
            Err(error) => {
                log::warn!("store: {} {key}: {error}", self.scope.as_str());
                None
            }
        }
    }

    /// The text of `key`, never waiting behind a write: on its own
    /// connection when the database is on disk, else on the writer's only
    /// when no write holds it. None when it can't be read now.
    fn read(&self, key: &str) -> Option<String> {
        self.read_by(key, |conn| read(conn, key))
    }

    /// `read`, with the row's seal.
    fn read_sealed(&self, key: &str) -> Option<(String, Option<Vec<u8>>)> {
        self.read_by(key, |conn| read_sealed(conn, key))
    }

    fn read_by<T>(
        &self,
        key: &str,
        query: impl Fn(&Connection) -> rusqlite::Result<Option<T>>,
    ) -> Option<T> {
        if let Some(Some(path)) = self.reads.get() {
            let mut reader = self.reader.lock().unwrap_or_else(|e| e.into_inner());
            if reader.is_none() {
                match open_reader(path) {
                    Ok(conn) => *reader = Some(conn),
                    Err(error) => {
                        log::warn!("store: {} reader: {error:?}", self.scope.as_str())
                    }
                }
            }
            if let Some(conn) = reader.as_ref() {
                return match query(conn) {
                    Ok(text) => text,
                    Err(error) => {
                        log::warn!("store: {} {key}: {error}", self.scope.as_str());
                        // Opened again next time: the file may have been
                        // set aside and made anew meanwhile.
                        *reader = None;
                        None
                    }
                };
            }
        }
        let mut open = match self.open.try_lock() {
            Ok(open) => open,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            // A write holds it; the first read waits for the first open.
            Err(TryLockError::WouldBlock) if self.reads.get().is_some() => {
                log::warn!("store: {} {key}: busy writing", self.scope.as_str());
                return None;
            }
            Err(TryLockError::WouldBlock) => self.lock(),
        };
        self.run(&mut open, key, |conn| query(conn)).flatten()
    }

    fn open(&self) -> Opened {
        let (path, legacy) = match &self.place {
            Place::Memory => return volatile(&[], Health::Ok, Import::All),
            Place::Disk { path, legacy } => (path, legacy),
        };
        // Shared with every other opener, so none opens the file while a
        // process sets it aside; dropped before `recover` takes it alone.
        let opened = match file_lock(path, Lock::Shared) {
            Err(LockError::Busy) => Err(Failure::Other(
                "another process is still recovering it".into(),
            )),
            _lock => open_retrying(path, legacy, false),
        };
        match opened {
            Ok(conn) => Opened {
                conn,
                health: Health::Ok,
            },
            Err(Failure::Corrupt(why)) => {
                log::warn!("store: {} is corrupt ({why})", path.display());
                recover(path, legacy)
            }
            Err(Failure::Other(error)) => {
                log::warn!(
                    "store: {}: {error}; in memory for this launch",
                    path.display()
                );
                // The file may hold what the user chose since the legacy
                // files were written: never a grant from them beside it.
                let import = if path.exists() || set_aside_exists(path) {
                    Import::NoGrants
                } else {
                    Import::All
                };
                volatile(legacy, Health::Volatile, import)
            }
        }
    }

    fn dump(&self) -> ScopeDump {
        let open = self.lock();
        let path = match &self.place {
            Place::Disk { path, .. } => Some(path.clone()),
            Place::Memory => None,
        };
        let mut dump = ScopeDump {
            scope: self.scope,
            path: path.clone(),
            health: Health::Missing,
            version: None,
            rows: Vec::new(),
        };
        let read_all = |conn: &Connection| -> rusqlite::Result<(i64, Vec<Row>)> {
            let version = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
            let mut statement = conn.prepare(
                "SELECT key, value, seal IS NOT NULL, updated_ms FROM record ORDER BY key",
            )?;
            let rows = statement
                .query_map([], |r| {
                    Ok(Row {
                        key: r.get(0)?,
                        value: r.get(1)?,
                        sealed: r.get(2)?,
                        updated_ms: r.get(3)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<Row>>>()?;
            Ok((version, rows))
        };
        let (health, read) = match (&*open, &path) {
            (Some(opened), _) => (opened.health, read_all(&opened.conn)),
            (None, None) => return dump,
            (None, Some(path)) if !path.exists() => return dump,
            (None, Some(path)) => {
                // Shared with openers, never beside a recovery. The lock
                // file is made only beside a database that exists.
                let _lock = file_lock(path, Lock::Shared).ok();
                (
                    Health::Ok,
                    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).and_then(
                        |conn| {
                            conn.busy_timeout(BUSY)?;
                            read_all(&conn)
                        },
                    ),
                )
            }
        };
        match read {
            Ok((version, rows)) => {
                dump.health = health;
                dump.version = Some(version);
                dump.rows = rows;
            }
            Err(_) if health == Health::Volatile => dump.health = health,
            Err(_) => dump.health = Health::Unreadable,
        }
        dump
    }
}

#[derive(Debug)]
enum Failure {
    /// SQLite says the file is no database or a damaged one.
    Corrupt(String),
    /// Anything else: permissions, a full disk, another process holding
    /// the lock past the deadline. The file may be fine, so it stays.
    Other(String),
}

impl From<rusqlite::Error> for Failure {
    fn from(error: rusqlite::Error) -> Self {
        match error.sqlite_error_code() {
            Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase) => {
                Failure::Corrupt(error.to_string())
            }
            _ => Failure::Other(error.to_string()),
        }
    }
}

/// Which legacy files a new database takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Import {
    All,
    /// All but the records that grant permissions (`Legacy::grants`).
    NoGrants,
}

/// Set the corrupt database at `path` aside and make it anew, one process
/// at a time: under an exclusive `flock` on `<name>.recover.lock`, the
/// database is checked again first, and one another process made anew
/// meanwhile is used as it is, with its `-wal` and `-shm`.
fn recover(path: &Path, legacy: &[Legacy]) -> Opened {
    let Ok(_lock) = file_lock(path, Lock::Exclusive) else {
        log::warn!(
            "store: another process is still recovering {}; in memory for this launch",
            path.display()
        );
        return volatile(legacy, Health::Volatile, Import::NoGrants);
    };
    match open_retrying(path, legacy, true) {
        Ok(conn) => {
            log::info!("store: {} was made anew meanwhile", path.display());
            return Opened {
                conn,
                health: Health::Recovered,
            };
        }
        Err(Failure::Corrupt(_)) => {}
        Err(Failure::Other(error)) => {
            log::warn!(
                "store: {}: {error}; in memory for this launch",
                path.display()
            );
            return volatile(legacy, Health::Volatile, Import::NoGrants);
        }
    }
    log::warn!("store: setting {} aside", path.display());
    let unix = now_ms() / 1000;
    if !quarantine(path, unix) {
        return volatile(legacy, Health::Volatile, Import::NoGrants);
    }
    match open_retrying(path, legacy, true) {
        Ok(conn) => {
            // Only now that the new copy is set aside and its replacement
            // works do the earlier copies go.
            prune_set_aside(path, unix);
            Opened {
                conn,
                health: Health::Recovered,
            }
        }
        Err(error) => {
            log::warn!(
                "store: {} again: {error:?}; in memory for this launch",
                path.display()
            );
            volatile(legacy, Health::Volatile, Import::NoGrants)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lock {
    /// Opening the database: any number of processes at once.
    Shared,
    /// Setting it aside and making it anew: one process, and no opener.
    Exclusive,
}

#[derive(Debug)]
enum LockError {
    /// The lock file couldn't be made, such as in a state folder that
    /// isn't one.
    Open,
    /// Another process held it past `RECOVER_WAIT`.
    Busy,
}

/// A `flock` on `<name>.recover.lock` beside `path`, held until the file
/// drops: shared around an ordinary open, exclusive around recovery, so no
/// process opens the database, or makes its `-wal` and `-shm` again,
/// while another sets it aside.
fn file_lock(path: &Path, lock: Lock) -> Result<std::fs::File, LockError> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut name = path.file_name().ok_or(LockError::Open)?.to_os_string();
    name.push(".recover.lock");
    if let Some(dir) = path.parent() {
        let _ = make_private_dir(dir);
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path.with_file_name(name))
        .map_err(|_| LockError::Open)?;
    let deadline = Instant::now() + RECOVER_WAIT;
    loop {
        let tried = match lock {
            Lock::Shared => file.try_lock_shared(),
            Lock::Exclusive => file.try_lock(),
        };
        match tried {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(std::fs::TryLockError::WouldBlock) => return Err(LockError::Busy),
            Err(std::fs::TryLockError::Error(_)) => return Err(LockError::Open),
        }
    }
}

/// How long a read waits for SQLite, which in WAL only waits while another
/// connection sets the WAL index up.
const READ_BUSY: Duration = Duration::from_millis(100);

/// A connection for reads to the database at `path`, open already: never
/// made here, and asked to write nothing.
fn open_reader(path: &Path) -> Result<Connection, Failure> {
    let _lock = match file_lock(path, Lock::Shared) {
        Err(LockError::Busy) => {
            return Err(Failure::Other(
                "another process is still recovering it".into(),
            ));
        }
        lock => lock,
    };
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(READ_BUSY)?;
    conn.pragma_update(None, "query_only", true)?;
    // A first read opens the `-wal` and `-shm`, still under the shared
    // lock, so never beside a recovery that sets them aside.
    conn.query_row("SELECT 1 FROM sqlite_master LIMIT 1", [], |_| Ok(()))
        .optional()?;
    Ok(conn)
}

/// `open_disk`, again on a failure that isn't corruption until
/// `OPEN_DEADLINE`: two processes opening a new database at once may both
/// try to switch it to WAL, and SQLite answers one of them busy at once
/// rather than wait, since waiting could deadlock. `recovering` when the
/// database is made again after corruption.
fn open_retrying(path: &Path, legacy: &[Legacy], recovering: bool) -> Result<Connection, Failure> {
    let deadline = Instant::now() + OPEN_DEADLINE;
    let mut tries = 0;
    loop {
        match open_disk(path, legacy, recovering, deadline) {
            Err(Failure::Other(_)) if Instant::now() < deadline => {
                tries += 1;
                let left = deadline.saturating_duration_since(Instant::now());
                std::thread::sleep(Duration::from_millis(20 * tries).min(left));
            }
            done => return done,
        }
    }
}

fn open_disk(
    path: &Path,
    legacy: &[Legacy],
    recovering: bool,
    deadline: Instant,
) -> Result<Connection, Failure> {
    let other = |e: std::io::Error| Failure::Other(e.to_string());
    if let Some(dir) = path.parent() {
        make_private_dir(dir).map_err(other)?;
    }
    create_private(path).map_err(other)?;
    tighten(path);
    let mut conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    // A short wait while opening, so all tries stay within the deadline;
    // the long one once the database is in use.
    let left = deadline.saturating_duration_since(Instant::now());
    conn.busy_timeout(OPEN_BUSY.min(left).max(Duration::from_millis(1)))?;
    let mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
    if !mode.eq_ignore_ascii_case("wal") {
        log::warn!("store: {} journal mode is {mode}", path.display());
    }
    conn.pragma_update(None, "synchronous", "FULL")?;
    let check: String = conn.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
    if check != "ok" {
        return Err(Failure::Corrupt(check));
    }
    let import = if recovering || set_aside_exists(path) {
        Import::NoGrants
    } else {
        Import::All
    };
    migrate(&mut conn, legacy, import)?;
    conn.busy_timeout(BUSY)?;
    for sidecar in ["-wal", "-shm"] {
        let mut name = path.as_os_str().to_os_string();
        name.push(sidecar);
        tighten(Path::new(&name));
    }
    Ok(conn)
}

/// The state folder, made only the user can open it when it isn't there.
fn make_private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
}

/// The database file, made only the user can read it before SQLite opens
/// it. SQLite gives its `-wal` and `-shm` the same mode.
fn create_private(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
    {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e),
    }
}

/// A file others may read or write, such as a database an earlier build or
/// a copy left readable, made the user's alone. Folders are left alone.
fn tighten(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let Ok(meta) = std::fs::metadata(path) else {
        return;
    };
    if !meta.is_file() || meta.permissions().mode() & 0o077 == 0 {
        return;
    }
    if let Err(error) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
        log::warn!("store: make {} private: {error}", path.display());
    }
}

/// Whether a corrupt copy of `path` was set aside: the database existed
/// before, whatever is at `path` now.
fn set_aside_exists(path: &Path) -> bool {
    let (Some(name), Some(dir)) = (path.file_name().and_then(|n| n.to_str()), path.parent()) else {
        return false;
    };
    let prefix = format!("{name}.corrupt-");
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .any(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|f| strip_prefix_icase(f, &prefix).is_some())
        })
}

/// `file` after `prefix`, matched without case: APFS finds `Work` at
/// `work`, so a marker named for either is the same database's.
fn strip_prefix_icase<'a>(file: &'a str, prefix: &str) -> Option<&'a str> {
    let head = file.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &file[prefix.len()..])
}

/// A database in memory, with the legacy files imported, for this launch.
fn volatile(legacy: &[Legacy], health: Health, import: Import) -> Opened {
    let mut conn = Connection::open_in_memory().expect("SQLite opens a database in memory");
    if let Err(error) = migrate(&mut conn, legacy, import) {
        log::warn!("store: in memory: {error}");
    }
    Opened { conn, health }
}

/// Make the schema and import the legacy files, once. The version is read
/// again under the write lock: another process may have done it meanwhile.
/// A newer version than this one is left alone.
fn migrate(conn: &mut Connection, legacy: &[Legacy], import: Import) -> rusqlite::Result<()> {
    let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if version >= VERSION {
        return Ok(());
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: i64 = tx.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if version < VERSION {
        tx.execute_batch(SCHEMA)?;
        if version == 0 {
            import_legacy(&tx, legacy, import)?;
        }
        tx.pragma_update(None, "user_version", VERSION)?;
    }
    tx.commit()
}

/// Each legacy file's text, verbatim, under its key, unless the key has a
/// record already. A grant only on `Import::All`; a stamped file's bare
/// list with its modification time.
fn import_legacy(conn: &Connection, legacy: &[Legacy], import: Import) -> rusqlite::Result<()> {
    for file in legacy {
        if file.grants && import == Import::NoGrants {
            continue;
        }
        let text = if file.presence {
            file.path.exists().then(|| "{}".to_string())
        } else {
            std::fs::read_to_string(&file.path).ok()
        };
        let Some(text) = text else { continue };
        let at = std::fs::metadata(&file.path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or_else(now_ms, |d| d.as_millis() as i64);
        let text = match serde_json::from_str::<Value>(&text) {
            Ok(list @ Value::Array(_)) if file.stamp => {
                json!({ "savedMs": at, "displays": list }).to_string()
            }
            _ => text,
        };
        conn.execute(
            "INSERT OR IGNORE INTO record (key, value, seal, updated_ms) VALUES (?1, ?2, NULL, ?3)",
            rusqlite::params![file.key, text, at],
        )?;
    }
    Ok(())
}

fn read(conn: &Connection, key: &str) -> rusqlite::Result<Option<String>> {
    conn.query_row("SELECT value FROM record WHERE key = ?1", [key], |r| {
        r.get(0)
    })
    .optional()
}

fn read_sealed(
    conn: &Connection,
    key: &str,
) -> rusqlite::Result<Option<(String, Option<Vec<u8>>)>> {
    conn.query_row(
        "SELECT value, seal FROM record WHERE key = ?1",
        [key],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()
}

/// Write `value` under `key` with `seal`, or none: an unsealed write
/// clears a seal, so a sealed record written by `put` reads `Unsealed`.
fn write(conn: &Connection, key: &str, value: &str, seal: Option<&[u8]>) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO record (key, value, seal, updated_ms) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, seal = excluded.seal,
         updated_ms = excluded.updated_ms",
        rusqlite::params![key, value, seal, now_ms()],
    )?;
    Ok(())
}

/// The names a database at `path` keeps, `-wal` and `-shm` first, and its
/// folder.
fn stems(path: &Path) -> Option<(&Path, [String; 3])> {
    let name = path.file_name()?.to_str()?;
    let dir = path.parent()?;
    Some((
        dir,
        [
            format!("{name}-wal"),
            format!("{name}-shm"),
            name.to_string(),
        ],
    ))
}

/// Set a corrupt database aside as `<name>.corrupt-<unix>`, with its
/// `-wal` and `-shm`. The `-wal` and `-shm` go first: a process opening
/// `<name>` anew must never find the old `-wal` beside it and replay it.
///
/// A marker, `<name>.corrupt-<unix>.marker`, is on disk before anything
/// moves, and stays when the database can't be moved and is deleted
/// instead: whatever fails after, the next launch knows a database was
/// here and never imports a grant from the legacy files. Earlier copies
/// stay until `prune_set_aside`. False, with nothing moved, when the
/// marker can't be written.
fn quarantine(path: &Path, unix: i64) -> bool {
    let Some((dir, stems)) = stems(path) else {
        return false;
    };
    let marker = dir.join(format!("{}.corrupt-{unix}.marker", stems[2]));
    let marked = std::fs::write(&marker, b"")
        .and_then(|()| std::fs::File::open(&marker)?.sync_all())
        .and_then(|()| std::fs::File::open(dir)?.sync_all());
    if let Err(error) = marked {
        log::warn!("store: mark {} corrupt: {error}", path.display());
        return false;
    }
    let mut moved = true;
    for stem in &stems {
        let from = dir.join(stem);
        if from.exists() {
            let to = dir.join(format!("{stem}.corrupt-{unix}"));
            if let Err(error) = std::fs::rename(&from, &to) {
                log::warn!("store: set aside {}: {error}", from.display());
                let _ = std::fs::remove_file(&from);
                if stem == &stems[2] {
                    moved = false;
                }
            }
        }
    }
    // The database set aside is the mark now.
    if moved && dir.join(format!("{}.corrupt-{unix}", stems[2])).exists() {
        let _ = std::fs::remove_file(&marker);
    }
    true
}

/// Remove the copies set aside before the one of `unix`, and their
/// markers, keeping the newest only.
fn prune_set_aside(path: &Path, unix: i64) {
    let Some((dir, stems)) = stems(path) else {
        return;
    };
    let keep = unix.to_string();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let file = entry.file_name();
        let Some(file) = file.to_str() else { continue };
        let earlier = stems.iter().any(|stem| {
            strip_prefix_icase(file, &format!("{stem}.corrupt-"))
                .is_some_and(|rest| rest.split('.').next() != Some(keep.as_str()))
        });
        if earlier {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markers_match_without_case() {
        let dir = std::env::temp_dir().join(format!("as-store-icase-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("State-Work.sqlite3.corrupt-3.marker"), b"").unwrap();
        assert!(set_aside_exists(&dir.join("state-work.sqlite3")));
        assert!(!set_aside_exists(&dir.join("state-other.sqlite3")));
        std::fs::write(dir.join("State-Work.sqlite3.corrupt-1"), b"").unwrap();
        prune_set_aside(&dir.join("state-work.sqlite3"), 3);
        assert!(!dir.join("State-Work.sqlite3.corrupt-1").exists());
        assert!(dir.join("State-Work.sqlite3.corrupt-3.marker").exists());
        let _ = std::fs::remove_dir_all(&dir);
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
        let dir = std::env::temp_dir().join(format!("as-store-mark-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("state.sqlite3");
        std::fs::write(&path, b"garbage").unwrap();
        std::fs::write(dir.join("state.sqlite3.corrupt-1"), b"older").unwrap();
        // The copy's name is taken by a folder that isn't empty: the
        // database can't move there and is deleted instead.
        let taken = dir.join("state.sqlite3.corrupt-42");
        std::fs::create_dir_all(taken.join("in")).unwrap();

        assert!(quarantine(&path, 42));
        assert!(!path.exists());
        assert!(dir.join("state.sqlite3.corrupt-42.marker").exists());
        // Nothing earlier goes before the replacement opens.
        assert!(dir.join("state.sqlite3.corrupt-1").exists());
        std::fs::remove_dir_all(&taken).unwrap();
        std::fs::remove_file(dir.join("state.sqlite3.corrupt-1")).unwrap();
        // The marker alone says a database was here.
        assert!(set_aside_exists(&path));

        // Once the replacement works, only this copy's files stay.
        std::fs::write(dir.join("state.sqlite3.corrupt-7"), b"old").unwrap();
        std::fs::write(dir.join("state.sqlite3-wal.corrupt-7"), b"old").unwrap();
        prune_set_aside(&path, 42);
        let mut left: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        left.sort();
        assert_eq!(left, ["state.sqlite3.corrupt-42.marker"]);
        let _ = std::fs::remove_dir_all(&dir);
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
}
