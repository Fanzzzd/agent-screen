use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock, TryLockError};
use std::time::{Duration, Instant};

use rusqlite::{Connection, ErrorCode, OpenFlags, OptionalExtension};

use crate::migration::{Import, Legacy, legacy_files, migrate};
use crate::{Health, Row, Scope, ScopeDump};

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

pub(super) struct Part {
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

/// What a read found.
pub(super) enum Found<T> {
    Row(T),
    Missing,
    /// It can't be read now.
    Unreadable,
}

impl<T> From<Option<T>> for Found<T> {
    fn from(row: Option<T>) -> Self {
        row.map_or(Self::Missing, Self::Row)
    }
}

impl<T> Found<T> {
    pub(super) fn row(self) -> Option<T> {
        match self {
            Self::Row(row) => Some(row),
            Self::Missing | Self::Unreadable => None,
        }
    }
}

enum Place {
    Disk { path: PathBuf, legacy: Vec<Legacy> },
    Memory,
}

struct Opened {
    conn: Connection,
    health: Health,
}

pub(super) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

impl Part {
    pub(super) fn disk(scope: Scope, dir: &Path, path: PathBuf, instance: Option<&str>) -> Self {
        Self::new(
            scope,
            Place::Disk {
                path,
                legacy: legacy_files(dir, scope, instance),
            },
        )
    }

    pub(super) fn memory(scope: Scope) -> Self {
        Self::new(scope, Place::Memory)
    }

    fn new(scope: Scope, place: Place) -> Self {
        Self {
            scope,
            place,
            open: Mutex::new(None),
            reader: Mutex::new(None),
            reads: OnceLock::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Option<Opened>> {
        self.open.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Run `job` on the open database, opening it first. None, logged,
    /// when it fails.
    pub(super) fn with<T>(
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
    pub(super) fn with_durable<T>(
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

    /// Whether every process reads what this part writes: a file, open,
    /// never memory, neither a store made in memory nor a file that fell
    /// back to it (`Health::Volatile`).
    pub(super) fn shared(&self) -> bool {
        let mut open = self.lock();
        let opened = open.get_or_insert_with(|| self.open());
        matches!(self.place, Place::Disk { .. })
            && matches!(opened.health, Health::Ok | Health::Recovered)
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
    pub(super) fn read(&self, key: &str) -> Option<String> {
        self.read_by(key, |conn| read(conn, key)).row()
    }

    /// `read`, telling a missing record from one that can't be read now.
    pub(super) fn read_known(&self, key: &str) -> Found<String> {
        self.read_by(key, |conn| read(conn, key))
    }

    /// `read`, with the row's seal.
    pub(super) fn read_sealed(&self, key: &str) -> Option<(String, Option<Vec<u8>>)> {
        self.read_by(key, |conn| read_sealed(conn, key)).row()
    }

    fn read_by<T>(
        &self,
        key: &str,
        query: impl Fn(&Connection) -> rusqlite::Result<Option<T>>,
    ) -> Found<T> {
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
                    Ok(text) => Found::from(text),
                    Err(error) => {
                        log::warn!("store: {} {key}: {error}", self.scope.as_str());
                        // Opened again next time: the file may have been
                        // set aside and made anew meanwhile.
                        *reader = None;
                        Found::Unreadable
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
                return Found::Unreadable;
            }
            Err(TryLockError::WouldBlock) => self.lock(),
        };
        self.run(&mut open, key, |conn| query(conn))
            .map_or(Found::Unreadable, Found::from)
    }

    fn open(&self) -> Opened {
        let (path, legacy) = match &self.place {
            Place::Memory => return volatile(&[], Health::Ok, Import::All),
            Place::Disk { path, legacy } => (path, legacy),
        };
        // Shared with every other opener, so none opens the file while a
        // process sets it aside; dropped before `recover` takes it alone.
        let opened = match file_lock(path, RECOVER, Lock::Shared, RECOVER_WAIT) {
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

    /// A `flock` on `<name>.<what>.lock` beside the database, held until
    /// it drops; waits up to `wait`. None in memory, where no other
    /// process can see it.
    pub(super) fn side_lock(
        &self,
        what: &str,
        lock: Lock,
        wait: Duration,
    ) -> Result<Option<std::fs::File>, LockError> {
        match &self.place {
            Place::Memory => Ok(None),
            Place::Disk { path, .. } => file_lock(path, what, lock, wait).map(Some),
        }
    }

    pub(super) fn dump(&self) -> ScopeDump {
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
                let _lock = file_lock(path, RECOVER, Lock::Shared, RECOVER_WAIT).ok();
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

/// Set the corrupt database at `path` aside and make it anew, one process
/// at a time: under an exclusive `flock` on `<name>.recover.lock`, the
/// database is checked again first, and one another process made anew
/// meanwhile is used as it is, with its `-wal` and `-shm`.
fn recover(path: &Path, legacy: &[Legacy]) -> Opened {
    let Ok(_lock) = file_lock(path, RECOVER, Lock::Exclusive, RECOVER_WAIT) else {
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
pub(super) enum Lock {
    /// Any number of holders at once: openers of the database, or
    /// identities not saved yet.
    Shared,
    /// One holder, and no shared one: a recovery, or a ColorSync reclaim.
    Exclusive,
}

#[derive(Debug)]
pub(super) enum LockError {
    /// The lock file couldn't be made, such as in a state folder that
    /// isn't one.
    Open,
    /// Another process held it past the wait.
    Busy,
}

/// The lock file beside a database that recovery takes alone.
const RECOVER: &str = "recover";

/// A `flock` on `<name>.<what>.lock` beside `path`, held until the file
/// drops, waiting up to `wait` for it. On `<name>.recover.lock`: shared
/// around an ordinary open, exclusive around recovery, so no process opens
/// the database, or makes its `-wal` and `-shm` again, while another sets
/// it aside.
fn file_lock(
    path: &Path,
    what: &str,
    lock: Lock,
    wait: Duration,
) -> Result<std::fs::File, LockError> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut name = path.file_name().ok_or(LockError::Open)?.to_os_string();
    name.push(format!(".{what}.lock"));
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
    let deadline = Instant::now() + wait;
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
    let _lock = match file_lock(path, RECOVER, Lock::Shared, RECOVER_WAIT) {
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
pub(super) fn set_aside_exists(path: &Path) -> bool {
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

pub(super) fn read(conn: &Connection, key: &str) -> rusqlite::Result<Option<String>> {
    conn.query_row("SELECT value FROM record WHERE key = ?1", [key], |r| {
        r.get(0)
    })
    .optional()
}

pub(super) fn read_sealed(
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
pub(super) fn write(
    conn: &Connection,
    key: &str,
    value: &str,
    seal: Option<&[u8]>,
) -> rusqlite::Result<()> {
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
pub(super) fn quarantine(path: &Path, unix: i64) -> bool {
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
pub(super) fn prune_set_aside(path: &Path, unix: i64) {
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
