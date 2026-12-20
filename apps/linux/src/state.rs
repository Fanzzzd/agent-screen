//! Instance state store and App Notes cache backed by `agent_screen_store::Store`.

use agent_screen_model::app_notes::{AppNote, AppNotes, NoteError};
use agent_screen_store::{Record, Scope, Store};
use parking_lot::{Mutex, MutexGuard};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

/// Persisted display ownership and profile binding stored in SQLite via `crates/store`.
/// Survives consecutive daemon restarts prior to client reconnection, and binds
/// ownership + profile reuse to one exact Sway compositor `(pid, starttime_ticks)`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SavedDisplayMeta {
    pub display_id: u32,
    pub session_key: String,
    pub profile_token: String,
    pub sway_pid: Option<(u32, u64)>,
    #[serde(default)]
    pub in_takeover: bool,
    #[serde(default)]
    pub user_takeover: bool,
    #[serde(default)]
    pub help_reason: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct SavedDisplaysRecord {
    displays: Vec<SavedDisplayMeta>,
}

impl Record for SavedDisplaysRecord {
    const KEY: &'static str = "linux-displays";
    const SCOPE: Scope = Scope::Instance;

    fn decode(text: &str) -> Option<Self> {
        serde_json::from_str(text).ok()
    }

    fn encode(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| r#"{"displays":[]}"#.to_string())
    }
}

pub(crate) fn load_saved_displays() -> Vec<SavedDisplayMeta> {
    store()
        .get::<SavedDisplaysRecord>()
        .map(|r| r.displays)
        .unwrap_or_default()
}

pub(crate) fn save_displays(entries: &[SavedDisplayMeta]) {
    let record = SavedDisplaysRecord {
        displays: entries.to_vec(),
    };
    if !store().put(&record) {
        tracing::warn!("could not persist Linux display ownership record");
    }
}

fn state_dir() -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|h| h.join(".local/state")))
        .unwrap_or_else(|| std::env::temp_dir().join("agent-screen-state"));
    base.join("agent-screen")
}

/// Runtime directory for ephemeral sockets and per-display compositor workspaces.
pub(crate) fn runtime_dir() -> PathBuf {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let suffix = match agent_screen_mcp::endpoint::instance() {
        Some(name) => format!("agent-screen-{name}"),
        None => "agent-screen".to_string(),
    };
    base.join(suffix)
}

/// Generate a cryptographically random token for one display lifetime's app profile dir.
pub(crate) fn generate_profile_token() -> anyhow::Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes)
        .map_err(|e| anyhow::anyhow!("CSPRNG failed while creating display profile token: {e}"))?;
    let mut hex = String::with_capacity(32);
    for b in bytes {
        use std::fmt::Write as _;
        write!(&mut hex, "{b:02x}").expect("writing hex into String cannot fail");
    }
    Ok(hex)
}

/// App profile directory scoped to one unique display lifetime token so a new
/// session can never inherit another session's browser cookies or profile state
/// even when display IDs reset after a daemon restart.
pub(crate) fn profiles_dir_for_token(token: &str) -> PathBuf {
    let inst = agent_screen_mcp::endpoint::instance().unwrap_or_else(|| "default".to_string());
    state_dir().join("profiles").join(inst).join(token)
}

/// Acquire an exclusive non-blocking lock for this daemon instance before
/// starting Web Preview or recovering surviving compositors.
pub(crate) fn acquire_instance_lock() -> anyhow::Result<std::fs::File> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::PermissionsExt;

    let sock = agent_screen_mcp::endpoint::socket_path();
    let dir = sock
        .parent()
        .ok_or_else(|| anyhow::anyhow!("control socket has no parent directory"))?;
    fs_err::create_dir_all(dir)?;
    fs_err::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).ok();

    let lock_name = match agent_screen_mcp::endpoint::instance() {
        Some(name) => format!("daemon-{name}.lock"),
        None => "daemon.lock".to_string(),
    };
    let lock_path = dir.join(lock_name);
    let file = fs_err::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)?
        .into_file();
    fs_err::set_permissions(&lock_path, std::fs::Permissions::from_mode(0o600)).ok();

    // SAFETY: `file.as_raw_fd()` is a valid open descriptor owned by `file`.
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        anyhow::bail!(
            "another Agent Screen daemon is already running (lock {} held: {err})",
            lock_path.display()
        );
    }
    Ok(file)
}

/// Shared persistent SQLite store for this instance.
pub(crate) fn store() -> &'static Store {
    static STORE: OnceLock<Store> = OnceLock::new();
    STORE.get_or_init(|| {
        let dir = state_dir();
        fs_err::create_dir_all(&dir).ok();
        Store::open(&dir, agent_screen_mcp::endpoint::instance().as_deref())
    })
}

fn notes_cache() -> MutexGuard<'static, AppNotes> {
    static CACHE: OnceLock<Mutex<AppNotes>> = OnceLock::new();
    CACHE
        .get_or_init(|| Mutex::new(store().get().unwrap_or_default()))
        .lock()
}

static NOTES_REVISION: AtomicU64 = AtomicU64::new(0);

pub(crate) fn get_app_note(bundle_id: &str) -> Option<AppNote> {
    notes_cache().get(bundle_id)
}

pub(crate) fn all_app_notes() -> AppNotes {
    notes_cache().clone()
}

pub(crate) fn change_app_notes<T>(
    mutate: impl FnOnce(&mut AppNotes) -> Result<T, NoteError>,
) -> Result<T, NoteError> {
    let mut cache = notes_cache();
    let mut notes = cache.clone();
    let result = mutate(&mut notes)?;
    if notes != *cache {
        if !store().put(&notes) {
            tracing::warn!("app notes: couldn't save them; they last until the daemon quits");
        }
        *cache = notes;
        NOTES_REVISION.fetch_add(1, Ordering::Relaxed);
    }
    Ok(result)
}

pub(crate) fn reply_app_note(bundle_id: Option<&str>) -> Option<serde_json::Value> {
    get_app_note(bundle_id?).map(|note| note.to_json())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_tokens_are_unique_and_hex() {
        let a = generate_profile_token().expect("token a");
        let b = generate_profile_token().expect("token b");
        assert_ne!(a, b);
        assert_eq!(a.len(), 32);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn saved_displays_record_roundtrips() {
        let rec = SavedDisplaysRecord {
            displays: vec![SavedDisplayMeta {
                display_id: 3,
                session_key: "sess-a".into(),
                profile_token: "deadbeef".into(),
                sway_pid: Some((4242, 999_111)),
                in_takeover: true,
                user_takeover: true,
                help_reason: Some("solve login".into()),
            }],
        };
        let encoded = rec.encode();
        let decoded = SavedDisplaysRecord::decode(&encoded).expect("decode");
        assert_eq!(decoded, rec);
        let mem = Store::open_in_memory();
        assert!(mem.put(&rec));
        assert_eq!(mem.get::<SavedDisplaysRecord>(), Some(rec));
    }
}
