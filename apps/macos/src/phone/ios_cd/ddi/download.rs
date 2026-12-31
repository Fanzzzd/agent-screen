//! Repair the pinned DDI cache. Publish each verified file atomically so a
//! later retry can reuse it. Mount only a complete, verified set.

use super::cache_detect::{ddi_cache_dir, detect_system_proxy};
use agent_screen_model::ios_coredevice::{
    CdFailure, CdStage, DDI_27B52_FILES, DdiSource, PinnedDdiFile, SystemProxy, ddi_download_urls,
};
use digest_io::IoWrapper;
use parking_lot::Mutex;
use sha2::{Digest, Sha384};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

const DOWNLOAD_SMALL_TIMEOUT: Duration = Duration::from_secs(30);
const DOWNLOAD_DMG_TIMEOUT: Duration = Duration::from_secs(120);

pub(super) fn acquire_pinned(
    on_stage: &dyn Fn(CdStage),
) -> Result<(PathBuf, DdiSource), CdFailure> {
    static LOCK: Mutex<()> = Mutex::new(());
    let _guard = LOCK.lock();
    let dest = ddi_cache_dir();
    let proxy = std::cell::OnceCell::new();
    let source = fill_missing(&dest, &DDI_27B52_FILES, on_stage, |file, path| {
        fetch_file(file, path, proxy.get_or_init(detect_system_proxy).as_ref())
    })?;
    Ok((dest, source))
}

fn valid_file(path: &Path, pin: &PinnedDdiFile) -> io::Result<bool> {
    let meta = match fs_err::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    if !meta.is_file() {
        return Err(io::Error::other(format!(
            "{} is not a regular file",
            pin.name
        )));
    }
    if meta.len() != pin.bytes {
        return Ok(false);
    }
    let mut hasher = IoWrapper(Sha384::new());
    let bytes = io::copy(&mut fs_err::File::open(path)?, &mut hasher)?;
    Ok(bytes == pin.bytes && hex::encode(hasher.0.finalize()) == pin.sha384)
}

fn cache_error(e: &io::Error) -> CdFailure {
    CdFailure::DdiCache {
        detail: e.to_string(),
    }
}

fn fill_missing(
    dest: &Path,
    files: &[PinnedDdiFile],
    on_stage: &dyn Fn(CdStage),
    mut fetch: impl FnMut(&PinnedDdiFile, &Path) -> Result<(), CdFailure>,
) -> Result<DdiSource, CdFailure> {
    let mut missing = Vec::new();
    for pin in files {
        if !valid_file(&dest.join(pin.name), pin).map_err(|e| cache_error(&e))? {
            missing.push(pin);
        }
    }
    if missing.is_empty() {
        return Ok(DdiSource::Cache);
    }
    fs_err::create_dir_all(dest).map_err(|e| cache_error(&e))?;
    let staging = tempfile::tempdir_in(dest).map_err(|e| cache_error(&e))?;
    let total: u64 = missing.iter().map(|f| f.bytes).sum();
    let mut done = 0;
    on_stage(CdStage::Downloading { pct: 0 });
    for file in missing {
        let path = staging.path().join(file.name);
        fetch(file, &path)?;
        if !valid_file(&path, file).map_err(|e| cache_error(&e))? {
            return Err(CdFailure::DdiHashMismatch {
                file: file.name.into(),
                detail: "Unexpected size or SHA-384 digest".into(),
            });
        }
        fs_err::rename(&path, dest.join(file.name)).map_err(|e| cache_error(&e))?;
        done += file.bytes;
        let pct = u8::try_from(done * 100 / total).unwrap_or(100);
        on_stage(CdStage::Downloading { pct });
    }
    Ok(DdiSource::Download)
}

/// Fetch one pinned file to `target_path`, trying each mirror in turn.
fn fetch_file(
    pinned: &PinnedDdiFile,
    target_path: &Path,
    proxy: Option<&SystemProxy>,
) -> Result<(), CdFailure> {
    let timeout = if pinned.bytes > 1_000_000 {
        DOWNLOAD_DMG_TIMEOUT
    } else {
        DOWNLOAD_SMALL_TIMEOUT
    };
    let mut tried_hosts = Vec::new();
    let mut last_err = String::new();

    for (host, url) in &ddi_download_urls(pinned.name) {
        tried_hosts.push((*host).to_string());
        tracing::info!(
            "ios_cd: downloading {} ({} bytes) from {host}",
            pinned.name,
            pinned.bytes
        );

        let mut args: Vec<String> = vec![
            "--http1.1".into(),
            "--connect-timeout".into(),
            "15".into(),
            "--retry".into(),
            "1".into(),
            "-fsSL".into(),
        ];
        if let Some(p) = proxy {
            args.push("-x".into());
            args.push(p.curl_arg());
        }
        args.push("-o".into());
        args.push(target_path.to_string_lossy().into_owned());
        args.push(url.clone());

        match crate::phone::run_cmd_with_timeout(Path::new("/usr/bin/curl"), &args, timeout) {
            Ok(out) if out.status.success() => return Ok(()),
            Ok(out) => {
                let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                last_err = if stderr.is_empty() {
                    format!("{host}: curl exited with {}", out.status)
                } else {
                    format!("{host}: {stderr}")
                };
                tracing::warn!(
                    "ios_cd: download of {} from {host} failed: {last_err}",
                    pinned.name
                );
            }
            Err(err) => {
                last_err = format!("{host}: {err}");
                tracing::warn!(
                    "ios_cd: curl invocation for {} from {host} failed: {err}",
                    pinned.name
                );
            }
        }
    }

    Err(CdFailure::DdiDownload {
        hosts: tried_hosts,
        detail: last_err,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_retry_reuses_verified_files_and_never_publishes_bad_bytes() {
        let root = tempfile::tempdir().unwrap();
        let cache = root.path();
        let file = PinnedDdiFile {
            name: "image",
            bytes: 3,
            sha384: "cb00753f45a35e8bb5a03d699ac65007272c32ab0eded1631a8b605a43ff5bed8086072ba1e7cc2358baeca134c825a7",
        };
        let files = [
            file,
            PinnedDdiFile {
                name: "metadata",
                ..file
            },
        ];
        let repair = |bad| {
            let mut requested = Vec::new();
            let result = fill_missing(cache, &files, &|_| {}, |f, path| {
                requested.push(f.name);
                let data = if bad && f.name == "metadata" {
                    "bad"
                } else {
                    "abc"
                };
                fs_err::write(path, data).unwrap();
                Ok(())
            });
            (result, requested)
        };
        assert!(matches!(
            repair(true).0,
            Err(CdFailure::DdiHashMismatch { .. })
        ));
        assert!(!cache.join("metadata").exists());
        let (result, requested) = repair(false);
        assert_eq!(result.unwrap(), DdiSource::Download);
        assert_eq!(requested, ["metadata"]);
        let (source, requested) = repair(false);
        assert_eq!(source.unwrap(), DdiSource::Cache);
        assert!(requested.is_empty());
        fs_err::write(cache.join("metadata"), "bad").unwrap();
        assert_eq!(repair(false).1, ["metadata"]);
    }

    #[test]
    fn a_local_io_failure_must_not_trigger_a_download() {
        let root = tempfile::tempdir().unwrap();
        let file = DDI_27B52_FILES[0];
        fs_err::create_dir(root.path().join(file.name)).unwrap();
        let result = fill_missing(root.path(), &[file], &|_| {}, |_, _| {
            panic!("a directory blocking the cache cannot be repaired by downloading")
        });
        assert!(matches!(result, Err(CdFailure::DdiCache { .. })));
    }
}
