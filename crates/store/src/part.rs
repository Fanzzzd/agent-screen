use parking_lot::{Mutex, MutexGuard};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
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
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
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
        self.open.lock()
    }

    /// Run the job under the writer lock and report where it committed.
    pub(super) fn with<T>(
        &self,
        key: &str,
        job: impl FnOnce(&mut Connection) -> rusqlite::Result<T>,
    ) -> rusqlite::Result<(T, Health)> {
        let mut open = self.lock();
        self.run(&mut open, key, job)
    }

    /// A volatile database takes the write for this launch only.
    pub(super) fn with_durable<T>(
        &self,
        key: &str,
        job: impl FnOnce(&mut Connection) -> rusqlite::Result<T>,
    ) -> Option<T> {
        let (done, health) = self.with(key, job).ok()?;
        (health != Health::Volatile).then_some(done)
    }

    /// `with`, on the connection `open` guards.
    fn run<T>(
        &self,
        open: &mut Option<Opened>,
        key: &str,
        job: impl FnOnce(&mut Connection) -> rusqlite::Result<T>,
    ) -> rusqlite::Result<(T, Health)> {
        let opened = open.get_or_insert_with(|| self.open());
        // Only the first call decides; a later one finds it set and keeps it.
        self.reads
            .set(match (&self.place, opened.health) {
                (Place::Disk { path, .. }, Health::Ok | Health::Recovered) => Some(path.clone()),
                _ => None,
            })
            .ok();
        job(&mut opened.conn)
            .inspect_err(|error| tracing::warn!("store: {} {key}: {error}", self.scope.as_str()))
            .map(|done| (done, opened.health))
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
            let mut reader = self.reader.lock();
            if reader.is_none() {
                match open_reader(path) {
                    Ok(conn) => *reader = Some(conn),
                    Err(error) => {
                        tracing::warn!("store: {} reader: {error:?}", self.scope.as_str());
                    }
                }
            }
            if let Some(conn) = reader.as_ref() {
                return match query(conn) {
                    Ok(text) => Found::from(text),
                    Err(error) => {
                        tracing::warn!("store: {} {key}: {error}", self.scope.as_str());
                        // Opened again next time: the file may have been
                        // set aside and made anew meanwhile.
                        *reader = None;
                        Found::Unreadable
                    }
                };
            }
        }
        let mut open = match self.open.try_lock() {
            Some(open) => open,
            // A write holds it; the first read waits for the first open.
            None if self.reads.get().is_some() => {
                tracing::warn!("store: {} {key}: busy writing", self.scope.as_str());
                return Found::Unreadable;
            }
            None => self.lock(),
        };
        self.run(&mut open, key, |conn| query(conn))
            .map_or(Found::Unreadable, |(row, _)| Found::from(row))
    }

    fn open(&self) -> Opened {
        let (path, legacy) = match &self.place {
            Place::Memory => return volatile(&[], Health::Ok, Import::All),
            Place::Disk { path, legacy } => (path, legacy),
        };
        // Shared with every other opener, so none opens the file while a
        // process sets it aside; dropped before `recover` takes it alone.
        let opened = file_lock(path, Lock::Shared)
            .map_err(Failure::from)
            .and_then(|_lock| open_retrying(path, legacy, false));
        match opened {
            Ok(conn) => Opened {
                conn,
                health: Health::Ok,
            },
            Err(Failure::Corrupt(why)) => {
                tracing::warn!("store: {} is corrupt ({why})", path.display());
                recover(path, legacy)
            }
            Err(Failure::Other(error)) => {
                tracing::warn!(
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
                let _lock = match file_lock(path, Lock::Shared) {
                    Ok(lock) => lock,
                    Err(error) => {
                        tracing::warn!("store: {} dump: {error}", path.display());
                        dump.health = Health::Unreadable;
                        return dump;
                    }
                };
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

#[derive(Debug, thiserror::Error)]
enum Failure {
    /// SQLite says the file is no database or a damaged one.
    #[error("corrupt database: {0}")]
    Corrupt(String),
    /// Anything else: permissions, a full disk, another process holding
    /// the lock past the deadline. The file may be fine, so it stays.
    #[error("{0}")]
    Other(String),
}

impl From<rusqlite::Error> for Failure {
    fn from(error: rusqlite::Error) -> Self {
        match error.sqlite_error_code() {
            Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase) => {
                Self::Corrupt(error.to_string())
            }
            _ => Self::Other(error.to_string()),
        }
    }
}

/// Set the corrupt database at `path` aside and make it anew, one process
/// at a time: under an exclusive `flock` on `<name>.recover.lock`, the
/// database is checked again first, and one another process made anew
/// meanwhile is used as it is, with its `-wal` and `-shm`.
fn recover(path: &Path, legacy: &[Legacy]) -> Opened {
    let _lock = match file_lock(path, Lock::Exclusive) {
        Ok(lock) => lock,
        Err(error) => {
            tracing::warn!(
                "store: cannot lock {} for recovery ({error}); in memory for this launch",
                path.display()
            );
            return volatile(legacy, Health::Volatile, Import::NoGrants);
        }
    };
    match open_retrying(path, legacy, true) {
        Ok(conn) => {
            tracing::info!("store: {} was made anew meanwhile", path.display());
            return Opened {
                conn,
                health: Health::Recovered,
            };
        }
        Err(Failure::Corrupt(_)) => {}
        Err(Failure::Other(error)) => {
            tracing::warn!(
                "store: {}: {error}; in memory for this launch",
                path.display()
            );
            return volatile(legacy, Health::Volatile, Import::NoGrants);
        }
    }
    tracing::warn!("store: setting {} aside", path.display());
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
            tracing::warn!(
                "store: {} again: {error:?}; in memory for this launch",
                path.display()
            );
            volatile(legacy, Health::Volatile, Import::NoGrants)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Lock {
    /// Opening the database: any number of processes at once.
    Shared,
    /// Setting it aside and making it anew: one process, and no opener.
    Exclusive,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum LockError {
    /// The lock file couldn't be created or opened, such as in a state folder
    /// that isn't a directory.
    #[error("could not open lock file: {0}")]
    Open(std::io::Error),
    /// The OS refused the `flock` syscall on the opened lock file.
    #[error("could not acquire lock file: {0}")]
    Lock(std::io::Error),
    /// The database path had no filename component.
    #[error("database path has no filename")]
    MissingName,
    /// Another process held it past `RECOVER_WAIT`.
    #[error("another process held lock file past deadline")]
    Busy,
}

impl From<LockError> for Failure {
    fn from(error: LockError) -> Self {
        match error {
            LockError::Busy => Self::Other("another process is still recovering it".into()),
            other => Self::Other(other.to_string()),
        }
    }
}

/// Acquire a bounded `flock` on `lock_path` (mode 0600 inside a mode 0700
/// parent directory), held until the returned file drops.
pub(crate) fn lock_file(lock_path: &Path, lock: Lock) -> Result<std::fs::File, LockError> {
    if let Some(dir) = lock_path.parent()
        && let Err(error) = make_private_dir(dir)
    {
        tracing::warn!("store: make {} private: {error}", dir.display());
    }
    let mut opts = fs_err::OpenOptions::new();
    opts.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use fs_err::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let file = opts.open(lock_path).map_err(LockError::Open)?.into_file();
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
            Err(std::fs::TryLockError::Error(err)) => return Err(LockError::Lock(err)),
        }
    }
}

/// A `flock` on `<name>.recover.lock` beside `path`, held until the file
/// drops: shared around an ordinary open, exclusive around recovery, so no
/// process opens the database, or makes its `-wal` and `-shm` again,
/// while another sets it aside.
fn file_lock(path: &Path, lock: Lock) -> Result<std::fs::File, LockError> {
    let mut name = path
        .file_name()
        .ok_or(LockError::MissingName)?
        .to_os_string();
    name.push(".recover.lock");
    lock_file(&path.with_file_name(name), lock)
}

/// How long a read waits for SQLite, which in WAL only waits while another
/// connection sets the WAL index up.
const READ_BUSY: Duration = Duration::from_millis(100);

/// A connection for reads to the database at `path`, open already: never
/// made here, and asked to write nothing.
fn open_reader(path: &Path) -> Result<Connection, Failure> {
    let _lock = file_lock(path, Lock::Shared)?;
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
        tracing::warn!("store: {} journal mode is {mode}", path.display());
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

/// Flush a directory entry update on Unix; Windows returns access denied on directory handles.
#[cfg_attr(
    not(unix),
    expect(
        clippy::unnecessary_wraps,
        reason = "Unix returns io::Result from sync_all"
    )
)]
pub(crate) fn sync_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        fs_err::File::open(dir)?.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Ok(())
    }
}

/// The state folder, made only the user can open it when it isn't there.
fn make_private_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
    }
    #[cfg(not(unix))]
    {
        fs_err::create_dir_all(dir)
    }
}

/// The database file, made only the user can read it before SQLite opens
/// it. SQLite gives its `-wal` and `-shm` the same mode.
fn create_private(path: &Path) -> std::io::Result<()> {
    let mut opts = fs_err::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use fs_err::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    match opts.open(path) {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e),
    }
}

/// A file others may read or write, such as a database an earlier build or
/// a copy left readable, made the user's alone. Folders are left alone.
fn tighten(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let Ok(meta) = fs_err::metadata(path) else {
            return;
        };
        let group_and_other = meta.permissions().mode() & 0o077;
        if !meta.is_file() || group_and_other == 0 {
            return;
        }
        if let Err(error) = fs_err::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
            tracing::warn!("store: make {} private: {error}", path.display());
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// Whether a corrupt copy of `path` was set aside: the database existed
/// before, whatever is at `path` now.
pub(super) fn set_aside_exists(path: &Path) -> bool {
    let (Some(name), Some(dir)) = (path.file_name().and_then(|n| n.to_str()), path.parent()) else {
        return false;
    };
    let prefix = format!("{name}.corrupt-");
    fs_err::read_dir(dir)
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
        tracing::warn!("store: in memory: {error}");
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
    let marked = fs_err::File::create(&marker)
        .and_then(|file| file.sync_all())
        .and_then(|()| sync_dir(dir));
    if let Err(error) = marked {
        tracing::warn!("store: mark {} corrupt: {error}", path.display());
        return false;
    }
    let mut moved = true;
    for stem in &stems {
        let from = dir.join(stem);
        if from.exists() {
            let to = dir.join(format!("{stem}.corrupt-{unix}"));
            if let Err(error) = fs_err::rename(&from, &to) {
                tracing::warn!("store: set aside {}: {error}", from.display());
                remove_file_logged(&from);
                if stem == &stems[2] {
                    moved = false;
                }
            }
        }
    }
    // The database set aside is the mark now.
    if moved && dir.join(format!("{}.corrupt-{unix}", stems[2])).exists() {
        remove_file_logged(&marker);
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
    for entry in fs_err::read_dir(dir).into_iter().flatten().flatten() {
        let file = entry.file_name();
        let Some(file) = file.to_str() else { continue };
        let earlier = stems.iter().any(|stem| {
            strip_prefix_icase(file, &format!("{stem}.corrupt-"))
                .is_some_and(|rest| rest.split('.').next() != Some(keep.as_str()))
        });
        if earlier {
            remove_file_logged(&entry.path());
        }
    }
}

fn remove_file_logged(path: &Path) {
    if let Err(error) = fs_err::remove_file(path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!("store: remove {}: {error}", path.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_reader_refuses_to_open_when_recovery_lock_cannot_be_acquired() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("state.sqlite3");
        let conn = open_retrying(&db, &[], false).unwrap();
        drop(conn);
        fs_err::remove_file(dir.path().join("state.sqlite3.recover.lock")).ok();
        fs_err::create_dir_all(dir.path().join("state.sqlite3.recover.lock")).unwrap();
        assert!(matches!(open_reader(&db), Err(Failure::Other(_))));
    }
}
