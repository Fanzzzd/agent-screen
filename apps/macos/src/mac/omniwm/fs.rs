//! Hardened filesystem operations for `OmniWM`'s `omniwm.external-claims`
//! directory tree. Directories must be real user-owned `0700` directories;
//! reads use `O_NOFOLLOW` + `fstat` ownership checks; atomic writes use a
//! unique PID/nonce temp file opened with `O_CREAT | O_EXCL | O_NOFOLLOW` and
//! mode `0600`.

use crate::mac::claims::gate::{CLOSED, Gate};
use agent_screen_model::omniwm_claims::{
    Acknowledgement, Capability, ClaimDocument, PROTOCOL, StartTime,
};
use fs_err::os::unix::fs::OpenOptionsExt;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

pub(super) const CLAIMS_SUBDIR: &str = "v1/claims";
const ACKS_SUBDIR: &str = "v1/acks";
const MAX_JSON_BYTES: u64 = 1 << 20;

fn current_euid() -> u32 {
    // SAFETY: `geteuid` has no preconditions and returns this process's effective UID.
    unsafe { libc::geteuid() }
}

fn is_single_name(name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    let mut components = Path::new(name).components();
    matches!(
        (components.next(), components.next()),
        (Some(Component::Normal(_)), None)
    )
}

pub(super) fn validate_secure_dir(path: &Path) -> Result<(), String> {
    let meta = fs_err::symlink_metadata(path)
        .map_err(|error| format!("could not inspect {}: {error}", path.display()))?;
    if meta.file_type().is_symlink() {
        return Err(format!("{} is a symlink", path.display()));
    }
    if !meta.is_dir() {
        return Err(format!("{} is not a directory", path.display()));
    }
    if meta.uid() != current_euid() {
        return Err(format!(
            "{} is not owned by the current user",
            path.display()
        ));
    }
    let mode = meta.permissions().mode() & 0o777;
    if mode != 0o700 {
        return Err(format!(
            "{} has permissions {mode:04o}, expected 0700",
            path.display()
        ));
    }
    Ok(())
}

pub(super) fn validate_subdir(root: &Path, relative: &str) -> Result<PathBuf, String> {
    validate_secure_dir(root)?;
    let mut current = root.to_path_buf();
    let mut saw_component = false;
    for component in Path::new(relative).components() {
        match component {
            Component::Normal(part) => {
                saw_component = true;
                current.push(part);
                validate_secure_dir(&current)?;
            }
            _ => {
                return Err(format!(
                    "invalid relative directory {relative:?} under {}",
                    root.display()
                ));
            }
        }
    }
    if !saw_component {
        return Err(format!("empty relative directory under {}", root.display()));
    }
    Ok(current)
}

fn read_secure_file(
    root: &Path,
    subdir: Option<&str>,
    name: &str,
) -> Option<(Vec<u8>, std::fs::Metadata)> {
    if !is_single_name(name) {
        return None;
    }
    let dir = if let Some(sub) = subdir {
        validate_subdir(root, sub).ok()?
    } else {
        validate_secure_dir(root).ok()?;
        root.to_path_buf()
    };
    let path = dir.join(name);
    let file = fs_err::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.uid() != current_euid() {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_JSON_BYTES + 1).read_to_end(&mut bytes).ok()?;
    if u64::try_from(bytes.len()).ok()? > MAX_JSON_BYTES {
        return None;
    }
    Some((bytes, meta))
}

pub(super) struct CapabilityFile {
    pub capability: Capability,
    pub modified: Option<std::time::Duration>,
}

pub(super) fn read_capability_raw(root: &Path) -> Option<CapabilityFile> {
    let (bytes, meta) = read_secure_file(root, None, "capability.json")?;
    Some(CapabilityFile {
        capability: serde_json::from_slice(&bytes).ok()?,
        modified: meta
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok()),
    })
}

pub(super) fn read_capability(root: &Path) -> Option<CapabilityFile> {
    read_capability_raw(root).filter(|file| file.capability.supports_version())
}

pub(super) fn read_ack(root: &Path, producer: &str) -> Option<Acknowledgement> {
    let (bytes, _) = read_secure_file(root, Some(ACKS_SUBDIR), &format!("{producer}.json"))?;
    serde_json::from_slice(&bytes).ok()
}

#[cfg(test)]
pub(super) fn ack_path(root: &Path, producer: &str) -> PathBuf {
    root.join(ACKS_SUBDIR).join(format!("{producer}.json"))
}

#[cfg(test)]
pub(super) fn claim_path(root: &Path, claims_directory: &str, producer: &str) -> PathBuf {
    root.join(claims_directory).join(format!("{producer}.json"))
}

pub(super) fn create_exclusive_temp(path: &Path) -> std::io::Result<fs_err::File> {
    fs_err::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
}

pub(super) fn write_atomic(
    root: &Path,
    claims_directory: &str,
    producer: &str,
    contents: &[u8],
    gate: &Gate,
) -> Result<(), String> {
    if !is_single_name(producer) {
        return Err(format!("invalid producer id {producer:?}"));
    }
    let directory = validate_subdir(root, claims_directory)?;
    let final_path = directory.join(format!("{producer}.json"));
    if let Ok(meta) = fs_err::symlink_metadata(&final_path) {
        if meta.file_type().is_symlink() {
            return Err(format!(
                "could not write {}: destination is a symlink",
                final_path.display()
            ));
        }
        if meta.uid() != current_euid() {
            return Err(format!(
                "could not write {}: destination is not owned by the current user",
                final_path.display()
            ));
        }
    }
    let temporary = directory.join(format!(
        ".{producer}.{}.{}.tmp",
        std::process::id(),
        super::nonce()
    ));
    let mut file = create_exclusive_temp(&temporary)
        .map_err(|error| format!("could not write {}: {error}", final_path.display()))?;
    let result = (|| -> Result<(), String> {
        let meta = file
            .metadata()
            .map_err(|error| format!("could not write {}: {error}", final_path.display()))?;
        if !meta.is_file() || meta.uid() != current_euid() {
            return Err(format!(
                "could not write {}: temporary file failed ownership check",
                final_path.display()
            ));
        }
        file.set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(|error| format!("could not write {}: {error}", final_path.display()))?;
        std::io::Write::write_all(&mut file, contents)
            .map_err(|error| format!("could not write {}: {error}", final_path.display()))?;
        file.sync_all()
            .map_err(|error| format!("could not write {}: {error}", final_path.display()))?;
        drop(file);
        validate_subdir(root, claims_directory)
            .map_err(|error| format!("could not write {}: {error}", final_path.display()))?;
        gate.put(
            || fs_err::rename(&temporary, &final_path),
            || remove_claim_file(root, producer),
        )
        .unwrap_or_else(|| Err(std::io::Error::other(CLOSED)))
        .map_err(|error| format!("could not write {}: {error}", final_path.display()))
    })();
    if result.is_err()
        && let Err(error) = fs_err::remove_file(&temporary)
    {
        tracing::debug!("omniwm: could not remove {}: {error}", temporary.display());
    }
    result
}

pub(super) fn remove_claim_file(root: &Path, producer: &str) {
    if !is_single_name(producer) {
        return;
    }
    let Ok(directory) = validate_subdir(root, CLAIMS_SUBDIR) else {
        return;
    };
    let path = directory.join(format!("{producer}.json"));
    let Ok(meta) = fs_err::symlink_metadata(&path) else {
        return;
    };
    if meta.file_type().is_symlink() || !meta.is_file() || meta.uid() != current_euid() {
        tracing::warn!(
            "omniwm: refusing to remove {}: failed regular-file ownership check",
            path.display()
        );
        return;
    }
    if let Err(error) = fs_err::remove_file(&path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!("omniwm: removing {} failed: {error}", path.display());
    }
}

/// Process liveness state for deciding whether a stale claim file may be removed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ProducerLiveness {
    Alive,
    Dead,
    Unknown,
}

/// Remove claim files in `v1/claims/` left behind by dead Agent Screen
/// processes (killed or crashed past the panic hook). Leaves live Agent Screen
/// instances, processes with indeterminate liveness, other producers' claim
/// files, and symlinks untouched.
pub(super) fn sweep_dead_in(
    root: &Path,
    own_producer_ids: &[String],
    liveness: impl Fn(i32, StartTime) -> ProducerLiveness,
) -> usize {
    let Ok(directory) = validate_subdir(root, CLAIMS_SUBDIR) else {
        return 0;
    };
    let Ok(entries) = fs_err::read_dir(&directory) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if name.starts_with('.')
            || !Path::new(&name)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
        {
            continue;
        }
        let Some((bytes, _)) = read_secure_file(root, Some(CLAIMS_SUBDIR), &name) else {
            continue;
        };
        let Ok(document) = serde_json::from_slice::<ClaimDocument>(&bytes) else {
            continue;
        };
        if document.protocol != PROTOCOL
            || document.producer.name.as_deref() != Some("Agent Screen")
        {
            continue;
        }
        if own_producer_ids.contains(&document.producer.id) {
            continue;
        }
        if liveness(document.producer.pid, document.producer.start_time) != ProducerLiveness::Dead {
            continue;
        }
        let path = directory.join(&name);
        let Ok(meta) = fs_err::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_file() || meta.uid() != current_euid() {
            continue;
        }
        if fs_err::remove_file(&path).is_ok() {
            removed += 1;
            tracing::info!("omniwm: removed {name}, left by an Agent Screen that is gone");
        }
    }
    removed
}
