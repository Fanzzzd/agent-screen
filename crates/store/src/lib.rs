//! Agent Screen's saved state (ADR 0035): one SQLite database per instance,
//! `state-<instance>.sqlite3`, and one for the Mac, `machine.sqlite3`, in
//! the state folder. Each holds records by key, a value of text each.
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
//! app kept before; one that can't be made at all lives in memory for this
//! launch (`Health::Volatile`).
//!
//! The JSON files of earlier versions are imported verbatim, once, when a
//! database is made, and left on disk: a downgraded app still finds them,
//! and the store never reads them again.

pub mod records;

use rusqlite::{Connection, ErrorCode, OpenFlags, OptionalExtension, TransactionBehavior};
use serde_json::{Value, json};
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

/// Which database a record lives in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// This instance's: `state-<instance>.sqlite3`, `state-default.sqlite3`
    /// for the user's own app. The e2e instance never writes the user's.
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

/// How long a write waits for another process's.
const BUSY: Duration = Duration::from_millis(5000);

/// The app's state, in two SQLite databases opened on first use.
pub struct Store {
    instance: Part,
    machine: Part,
}

struct Part {
    scope: Scope,
    place: Place,
    open: Mutex<Option<Opened>>,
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
}

/// Where earlier versions kept each record, by scope, for `instance`.
fn legacy_files(dir: &Path, scope: Scope, instance: Option<&str>) -> Vec<Legacy> {
    let named = instance.unwrap_or("default");
    // Some files had no suffix for the user's own app.
    let bare = |stem: &str| match instance {
        Some(i) => format!("{stem}-{i}.json"),
        None => format!("{stem}.json"),
    };
    let files: Vec<(&'static str, String, bool)> = match scope {
        Scope::Instance => vec![
            ("autonomy", format!("autonomy-{named}.json"), false),
            ("transit", format!("transit-{named}.json"), false),
            ("reports", format!("reports-{named}.json"), false),
            (
                "update-channel",
                format!("update-channel-{named}.json"),
                false,
            ),
            ("update-told", format!("update-{named}.json"), false),
            (
                "dismissed-phones",
                format!("dismissed-phones-{named}.json"),
                false,
            ),
            ("spaces-noticed", format!("spaces-noticed-{named}"), true),
            (
                "desktop-picture",
                format!("desktop-picture-{named}.txt"),
                false,
            ),
            ("serials", bare("serials"), false),
            ("bad-units", bare("bad-units"), false),
            ("mirrors", bare("mirrors"), false),
            ("ledger", bare("ledger"), false),
        ],
        Scope::Machine => vec![
            ("arrangements", "arrangements.json".into(), false),
            ("identities", "identities.json".into(), false),
        ],
    };
    files
        .into_iter()
        .map(|(key, name, presence)| Legacy {
            key,
            path: dir.join(name),
            presence,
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
    /// `dir`. Opens nothing yet, so it never fails.
    pub fn open(dir: &Path, instance: Option<&str>) -> Store {
        let name = format!("state-{}.sqlite3", instance.unwrap_or("default"));
        let part = |scope, path: PathBuf| Part {
            scope,
            place: Place::Disk {
                path,
                legacy: legacy_files(dir, scope, instance),
            },
            open: Mutex::new(None),
        };
        Store {
            instance: part(Scope::Instance, dir.join(name)),
            machine: part(Scope::Machine, dir.join("machine.sqlite3")),
        }
    }

    /// Databases in memory, for tests.
    pub fn open_in_memory() -> Store {
        let part = |scope| Part {
            scope,
            place: Place::Memory,
            open: Mutex::new(None),
        };
        Store {
            instance: part(Scope::Instance),
            machine: part(Scope::Machine),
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
        let text = self
            .part(R::SCOPE)
            .with(R::KEY, |conn| read(conn, R::KEY))??;
        R::decode(&text)
    }

    /// Replace the record. False when it couldn't be written.
    pub fn put<R: Record>(&self, record: &R) -> bool {
        not_in_job();
        debug_assert!(valid_key(R::KEY), "bad key {}", R::KEY);
        let value = record.encode();
        self.part(R::SCOPE)
            .with(R::KEY, |conn| {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                write(&tx, R::KEY, &value)?;
                tx.commit()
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
                write(&tx, R::KEY, &record.encode())?;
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
        let opened = open.get_or_insert_with(|| self.open());
        match job(&mut opened.conn) {
            Ok(out) => Some(out),
            Err(error) => {
                log::warn!("store: {} {key}: {error}", self.scope.as_str());
                None
            }
        }
    }

    fn open(&self) -> Opened {
        let (path, legacy) = match &self.place {
            Place::Memory => return volatile(&[], Health::Ok),
            Place::Disk { path, legacy } => (path, legacy),
        };
        match open_retrying(path, legacy) {
            Ok(conn) => Opened {
                conn,
                health: Health::Ok,
            },
            Err(Failure::Corrupt(why)) => {
                log::warn!(
                    "store: {} is corrupt ({why}); setting it aside",
                    path.display()
                );
                quarantine(path);
                match open_retrying(path, legacy) {
                    Ok(conn) => Opened {
                        conn,
                        health: Health::Recovered,
                    },
                    Err(error) => {
                        log::warn!(
                            "store: {} again: {error:?}; in memory for this launch",
                            path.display()
                        );
                        volatile(legacy, Health::Volatile)
                    }
                }
            }
            Err(Failure::Other(error)) => {
                log::warn!(
                    "store: {}: {error}; in memory for this launch",
                    path.display()
                );
                volatile(legacy, Health::Volatile)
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
            (None, Some(path)) => (
                Health::Ok,
                Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).and_then(
                    |conn| {
                        conn.busy_timeout(BUSY)?;
                        read_all(&conn)
                    },
                ),
            ),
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
    /// the lock past `BUSY`. The file may be fine, so it stays.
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

/// `open_disk`, again a few times on a failure that isn't corruption:
/// two processes opening a new database at once may both try to switch it
/// to WAL, and SQLite answers one of them busy at once rather than wait,
/// since waiting could deadlock.
fn open_retrying(path: &Path, legacy: &[Legacy]) -> Result<Connection, Failure> {
    let mut tries = 0;
    loop {
        match open_disk(path, legacy) {
            Err(Failure::Other(_)) if tries < 10 => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(20 * tries));
            }
            done => return done,
        }
    }
}

fn open_disk(path: &Path, legacy: &[Legacy]) -> Result<Connection, Failure> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| Failure::Other(e.to_string()))?;
    }
    create_private(path).map_err(|e| Failure::Other(e.to_string()))?;
    let mut conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(BUSY)?;
    let mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
    if !mode.eq_ignore_ascii_case("wal") {
        log::warn!("store: {} journal mode is {mode}", path.display());
    }
    conn.pragma_update(None, "synchronous", "FULL")?;
    let check: String = conn.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
    if check != "ok" {
        return Err(Failure::Corrupt(check));
    }
    migrate(&mut conn, legacy)?;
    Ok(conn)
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

/// A database in memory, with the legacy files imported, for this launch.
fn volatile(legacy: &[Legacy], health: Health) -> Opened {
    let mut conn = Connection::open_in_memory().expect("SQLite opens a database in memory");
    if let Err(error) = migrate(&mut conn, legacy) {
        log::warn!("store: in memory: {error}");
    }
    Opened { conn, health }
}

/// Make the schema and import the legacy files, once. The version is read
/// again under the write lock: another process may have done it meanwhile.
/// A newer version than this one is left alone.
fn migrate(conn: &mut Connection, legacy: &[Legacy]) -> rusqlite::Result<()> {
    let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if version >= VERSION {
        return Ok(());
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: i64 = tx.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if version < VERSION {
        tx.execute_batch(SCHEMA)?;
        if version == 0 {
            import(&tx, legacy)?;
        }
        tx.pragma_update(None, "user_version", VERSION)?;
    }
    tx.commit()
}

/// Each legacy file's text, verbatim, under its key, unless the key has a
/// record already.
fn import(conn: &Connection, legacy: &[Legacy]) -> rusqlite::Result<()> {
    for file in legacy {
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

fn write(conn: &Connection, key: &str, value: &str) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO record (key, value, seal, updated_ms) VALUES (?1, ?2, NULL, ?3)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, seal = NULL,
         updated_ms = excluded.updated_ms",
        rusqlite::params![key, value, now_ms()],
    )?;
    Ok(())
}

/// Set a corrupt database aside as `<name>.corrupt-<unix>`, with its
/// `-wal` and `-shm`, keeping only the newest such copy.
fn quarantine(path: &Path) {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return;
    };
    let Some(dir) = path.parent() else { return };
    let stems = [
        name.to_string(),
        format!("{name}-wal"),
        format!("{name}-shm"),
    ];
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let file = entry.file_name();
        let Some(file) = file.to_str() else { continue };
        let earlier = stems
            .iter()
            .any(|stem| file.starts_with(&format!("{stem}.corrupt-")));
        if earlier {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    let unix = now_ms() / 1000;
    for stem in &stems {
        let from = dir.join(stem);
        if from.exists() {
            let to = dir.join(format!("{stem}.corrupt-{unix}"));
            if let Err(error) = std::fs::rename(&from, &to) {
                log::warn!("store: set aside {}: {error}", from.display());
                let _ = std::fs::remove_file(&from);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
