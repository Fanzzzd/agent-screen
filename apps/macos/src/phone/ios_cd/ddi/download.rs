//! Download the pinned `27B52` DDI files with `curl` into a staging
//! directory, verify each, and move the set into the cache at once.

use super::cache_detect::{
    ddi_cache_dir, ddi_cache_root, detect_system_proxy, remove_dir_logged, remove_file_logged,
    verify_pinned_dir, verify_pinned_file,
};
use agent_screen_model::ios_coredevice::{
    CdFailure, CdStage, DDI_27B52_FILES, DDI_BUILD, DDI_TOTAL_BYTES, PinnedDdiFile, SystemProxy,
    ddi_download_urls,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Duration;

const DOWNLOAD_SMALL_TIMEOUT: Duration = Duration::from_secs(30);
const DOWNLOAD_DMG_TIMEOUT: Duration = Duration::from_secs(120);

pub(super) fn download_pinned_ddi(
    on_stage: &(dyn Fn(CdStage) + Send + Sync),
) -> Result<PathBuf, CdFailure> {
    static DOWNLOAD_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    static DOWNLOAD_SEQ: AtomicU64 = AtomicU64::new(1);

    let _guard = DOWNLOAD_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(PoisonError::into_inner);

    let cache_root = ddi_cache_root();
    let dest = ddi_cache_dir();

    // Another caller may have completed the download while we waited on the lock.
    if dest.is_dir() {
        match verify_pinned_dir(&dest) {
            Ok(()) => return Ok(dest),
            Err(err) => {
                log::warn!(
                    "ios_cd: cached DDI failed check before download: {}",
                    err.summary_en()
                );
                remove_dir_logged(&dest, "corrupt DDI cache before download");
            }
        }
    }

    std::fs::create_dir_all(&cache_root).map_err(|e| CdFailure::DdiDownload {
        hosts: Vec::new(),
        detail: format!("failed to create cache dir {}: {e}", cache_root.display()),
    })?;

    let proxy = detect_system_proxy();
    if let Some(ref p) = proxy {
        log::info!(
            "ios_cd: using macOS system proxy {} for DDI download",
            p.curl_arg()
        );
    }

    let pid = std::process::id();
    let seq = DOWNLOAD_SEQ.fetch_add(1, Ordering::Relaxed);
    let staging = cache_root.join(format!(".staging-{pid}-{seq}"));
    remove_dir_logged(&staging, "stale DDI staging dir");
    std::fs::create_dir_all(&staging).map_err(|e| CdFailure::DdiDownload {
        hosts: Vec::new(),
        detail: format!("failed to create staging dir {}: {e}", staging.display()),
    })?;

    let mut downloaded_bytes: u64 = 0;
    on_stage(CdStage::Downloading { pct: 0 });

    for pinned in &DDI_27B52_FILES {
        let target_path = staging.join(pinned.name);
        if let Err(err) = fetch_file(pinned, &target_path, proxy.as_ref()) {
            remove_dir_logged(&staging, "failed DDI download staging");
            return Err(err);
        }

        if let Err(hash_err) = verify_pinned_file(&target_path, pinned) {
            log::warn!(
                "ios_cd: downloaded {} failed verification: {}",
                pinned.name,
                hash_err.summary_en()
            );
            remove_dir_logged(&staging, "DDI hash mismatch staging");
            return Err(hash_err);
        }

        downloaded_bytes = downloaded_bytes.saturating_add(pinned.bytes);
        let pct = (downloaded_bytes.saturating_mul(100) / DDI_TOTAL_BYTES).min(100);
        on_stage(CdStage::Downloading {
            pct: u8::try_from(pct).unwrap_or(100),
        });
    }

    // Final full-directory verification before atomic rename into cache.
    if let Err(hash_err) = verify_pinned_dir(&staging) {
        remove_dir_logged(&staging, "final staging check failed");
        return Err(hash_err);
    }

    if dest.exists() {
        remove_dir_logged(&dest, "replacing existing DDI cache dir");
    }
    std::fs::rename(&staging, &dest).map_err(|e| {
        remove_dir_logged(&staging, "rename staging to cache failed");
        CdFailure::DdiDownload {
            hosts: Vec::new(),
            detail: format!(
                "failed to move staged DDI {} -> {}: {e}",
                staging.display(),
                dest.display()
            ),
        }
    })?;
    log::info!(
        "ios_cd: verified and cached pinned DDI {DDI_BUILD} at {}",
        dest.display()
    );
    Ok(dest)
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
        log::info!(
            "ios_cd: downloading {} ({} bytes) from {host}",
            pinned.name,
            pinned.bytes
        );
        remove_file_logged(target_path, "partial DDI file before retry");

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
                log::warn!(
                    "ios_cd: download of {} from {host} failed: {last_err}",
                    pinned.name
                );
            }
            Err(err) => {
                last_err = format!("{host}: {err}");
                log::warn!(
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
