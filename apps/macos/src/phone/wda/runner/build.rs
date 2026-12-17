//! Build WebDriverAgent with Xcode: find or download the pinned, SHA-256
//! verified Appium source, sign it with the user's team, and locate the
//! resulting `.xctestrun`.

use super::manager::{WdaEnvironment, generation_current, probe_environment, set_phase};
use crate::phone::xcode;
use agent_screen_model::wda::{
    WdaFailure, WdaPhase, classify_xcodebuild_error, parse_signing_identities, select_xctestrun,
    wda_bundle_id,
};
use parking_lot::Mutex;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

const WDA_VERSION: &str = "16.15.3";
const WDA_TARBALL_URL: &str =
    "https://github.com/appium/WebDriverAgent/archive/refs/tags/v16.15.3.tar.gz";
const WDA_TARBALL_SHA256: &str = "a232b9faaa47e33d5348dea362910a772ebf6f3b405d2a680ba9d488e30266e5";

const BUILD_TIMEOUT: Duration = Duration::from_secs(300);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(90);

pub(super) fn ensure_built(
    udid: &str,
    generation: u64,
    env: &WdaEnvironment,
    on_change: &(dyn Fn() + Send + Sync),
) -> Result<PathBuf, WdaFailure> {
    let Some(team_id) = env.team_id.as_deref() else {
        return Err(WdaFailure::NoSigningTeam);
    };
    let src_dir = if let Some(dir) = find_wda_source() {
        dir
    } else {
        set_phase(udid, generation, WdaPhase::Downloading, on_change);
        download_wda_source()?
    };
    if !generation_current(udid, generation) {
        return Err(WdaFailure::CommandFailed("cancelled".into()));
    }

    set_phase(udid, generation, WdaPhase::Building, on_change);
    let dd = derived_data_dir().ok_or_else(|| {
        WdaFailure::CommandFailed("HOME is unset; cannot locate Application Support".into())
    })?;
    fs_err::create_dir_all(&dd).map_err(|e| {
        WdaFailure::CommandFailed(format!(
            "failed to create DerivedData directory {}: {e}",
            dd.display()
        ))
    })?;

    let bundle_id = std::env::var("AGENTSCREEN_WDA_BUNDLE")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| wda_bundle_id(team_id));
    let proj = src_dir.join("WebDriverAgent.xcodeproj");
    tracing::info!(
        "wda {udid}: building WebDriverAgentRunner (team={team_id}, bundle={bundle_id})"
    );
    let args = [
        "build-for-testing".to_string(),
        "-project".into(),
        proj.to_string_lossy().into_owned(),
        "-scheme".into(),
        "WebDriverAgentRunner".into(),
        "-destination".into(),
        format!("id={udid}"),
        "-derivedDataPath".into(),
        dd.to_string_lossy().into_owned(),
        "-allowProvisioningUpdates".into(),
        format!("DEVELOPMENT_TEAM={team_id}"),
        "CODE_SIGN_STYLE=Automatic".into(),
        format!("PRODUCT_BUNDLE_IDENTIFIER={bundle_id}"),
    ];
    let out =
        crate::phone::run_cmd_with_timeout(Path::new("/usr/bin/xcodebuild"), &args, BUILD_TIMEOUT)
            .map_err(WdaFailure::CommandFailed)?;
    if !out.status.success() {
        let combined = format!(
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let failure = classify_xcodebuild_error(&combined);
        tracing::warn!(
            "wda {udid}: xcodebuild build-for-testing failed ({}) -> {failure:?}",
            out.status
        );
        return Err(failure);
    }
    probe_environment(true);
    find_xctestrun().ok_or_else(|| {
        WdaFailure::CommandFailed("xcodebuild finished without producing an .xctestrun file".into())
    })
}

fn wda_root_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(PathBuf::from(home).join("Library/Application Support/Agent Screen/wda"))
}

fn derived_data_dir() -> Option<PathBuf> {
    Some(wda_root_dir()?.join("dd"))
}

fn remove_file_if_exists(path: &Path, label: &str) {
    if let Err(err) = fs_err::remove_file(path)
        && err.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!("wda: failed to remove {label} {}: {err}", path.display());
    }
}

fn remove_dir_if_exists(path: &Path, label: &str) {
    if let Err(err) = fs_err::remove_dir_all(path)
        && err.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!("wda: failed to remove {label} {}: {err}", path.display());
    }
}

pub(super) fn find_xctestrun() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("AGENTSCREEN_WDA_XCTESTRUN")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
    {
        if p.is_file() {
            return Some(p);
        }
        tracing::warn!(
            "wda: AGENTSCREEN_WDA_XCTESTRUN points to missing file {}; ignoring override",
            p.display()
        );
    }
    let products = derived_data_dir()?.join("Build/Products");
    let rd = match fs_err::read_dir(&products) {
        Ok(rd) => rd,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
        Err(err) => {
            tracing::warn!(
                "wda: failed to scan DerivedData products {}: {err}",
                products.display()
            );
            return None;
        }
    };
    let mut names = Vec::new();
    for entry in rd {
        match entry {
            Ok(e) => {
                if let Ok(name) = e.file_name().into_string() {
                    names.push(name);
                }
            }
            Err(err) => {
                tracing::warn!("wda: failed to read entry in {}: {err}", products.display());
            }
        }
    }
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    select_xctestrun(&refs).map(|picked| products.join(picked))
}

pub(super) fn remove_stale_xctestruns() {
    let Some(dd) = derived_data_dir() else {
        return;
    };
    let products = dd.join("Build/Products");
    let rd = match fs_err::read_dir(&products) {
        Ok(rd) => rd,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
        Err(err) => {
            tracing::warn!(
                "wda: failed to scan {} while cleaning stale xctestruns: {err}",
                products.display()
            );
            return;
        }
    };
    for entry in rd {
        let entry = match entry {
            Ok(e) => e,
            Err(err) => {
                tracing::warn!(
                    "wda: failed to read entry in {} while cleaning stale xctestruns: {err}",
                    products.display()
                );
                continue;
            }
        };
        let p = entry.path();
        if p.extension().is_some_and(|e| e == "xctestrun") {
            remove_file_if_exists(&p, "stale xctestrun");
        }
    }
}

fn find_wda_source() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("AGENTSCREEN_WDA_SRC")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
    {
        if p.join("WebDriverAgent.xcodeproj").is_dir() {
            return Some(p);
        }
        tracing::warn!(
            "wda: AGENTSCREEN_WDA_SRC {} does not contain WebDriverAgent.xcodeproj; ignoring override",
            p.display()
        );
    }
    let managed = wda_root_dir()?.join(format!("src-v{WDA_VERSION}"));
    managed
        .join("WebDriverAgent.xcodeproj")
        .is_dir()
        .then_some(managed)
}

fn download_wda_source() -> Result<PathBuf, WdaFailure> {
    static DOWNLOAD_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    static DOWNLOAD_SEQ: AtomicU64 = AtomicU64::new(1);

    let _download_guard = DOWNLOAD_LOCK.get_or_init(|| Mutex::new(())).lock();
    let root = wda_root_dir().ok_or_else(|| WdaFailure::DownloadFailed("HOME is unset".into()))?;
    fs_err::create_dir_all(&root).map_err(|e| WdaFailure::DownloadFailed(e.to_string()))?;
    let dest = root.join(format!("src-v{WDA_VERSION}"));
    if dest.join("WebDriverAgent.xcodeproj").is_dir() {
        return Ok(dest);
    }
    let pid = std::process::id();
    let seq = DOWNLOAD_SEQ.fetch_add(1, Ordering::Relaxed);
    let archive = root.join(format!("wda-v{WDA_VERSION}-{pid}-{seq}.tar.gz"));
    fetch_archive(&archive)?;
    verify_archive(&archive)?;

    let staging = root.join(format!("staging-v{WDA_VERSION}-{pid}-{seq}"));
    remove_dir_if_exists(&staging, "stale WDA staging dir");
    fs_err::create_dir_all(&staging).map_err(|e| WdaFailure::DownloadFailed(e.to_string()))?;
    let tar_out = crate::phone::run_cmd_with_timeout(
        Path::new("/usr/bin/tar"),
        &[
            "-xzf",
            &archive.to_string_lossy(),
            "--strip-components=1",
            "-C",
            &staging.to_string_lossy(),
        ],
        Duration::from_secs(30),
    )
    .map_err(|e| {
        remove_file_if_exists(&archive, "WDA archive");
        remove_dir_if_exists(&staging, "WDA staging dir");
        tracing::warn!("wda: tar invocation failed: {e}");
        WdaFailure::DownloadFailed(e)
    })?;
    remove_file_if_exists(&archive, "extracted WDA archive");
    if !tar_out.status.success() {
        remove_dir_if_exists(&staging, "failed WDA staging dir");
        let stderr = String::from_utf8_lossy(&tar_out.stderr).trim().to_string();
        let detail = if stderr.is_empty() {
            format!("tar exited with {}", tar_out.status)
        } else {
            format!("tar failed ({}): {stderr}", tar_out.status)
        };
        tracing::warn!("wda: failed to extract WebDriverAgent source archive: {detail}");
        return Err(WdaFailure::DownloadFailed(detail));
    }
    if !staging.join("WebDriverAgent.xcodeproj").is_dir() {
        remove_dir_if_exists(&staging, "incomplete WDA staging dir");
        tracing::warn!("wda: extracted WebDriverAgent archive missing WebDriverAgent.xcodeproj");
        return Err(WdaFailure::DownloadFailed(
            "extracted WebDriverAgent archive missing WebDriverAgent.xcodeproj".into(),
        ));
    }
    if dest.join("WebDriverAgent.xcodeproj").is_dir() {
        remove_dir_if_exists(&staging, "duplicate WDA staging dir");
        return Ok(dest);
    }
    remove_dir_if_exists(&dest, "previous WDA source dir");
    fs_err::rename(&staging, &dest).map_err(|e| {
        remove_dir_if_exists(&staging, "unmoved WDA staging dir");
        tracing::warn!(
            "wda: failed to move staged source {} -> {}: {e}",
            staging.display(),
            dest.display()
        );
        WdaFailure::DownloadFailed(e.to_string())
    })?;
    Ok(dest)
}

/// Downloads the pinned WDA tarball to `archive` with curl.
fn fetch_archive(archive: &Path) -> Result<(), WdaFailure> {
    let mut curl_args: Vec<String> = vec![
        "--http1.1".into(),
        "--retry".into(),
        "2".into(),
        "-fsSL".into(),
    ];
    if let Some(proxy) = crate::phone::ios_cd::ddi::detect_system_proxy() {
        tracing::info!(
            "wda: using macOS system proxy {} for WDA download",
            proxy.curl_arg()
        );
        curl_args.push("-x".into());
        curl_args.push(proxy.curl_arg());
    }
    curl_args.push("-o".into());
    curl_args.push(archive.to_string_lossy().into_owned());
    curl_args.push(WDA_TARBALL_URL.into());
    let out = crate::phone::run_cmd_with_timeout(
        Path::new("/usr/bin/curl"),
        &curl_args,
        DOWNLOAD_TIMEOUT,
    )
    .map_err(|e| {
        tracing::warn!("wda: curl invocation failed: {e}");
        WdaFailure::DownloadFailed(e)
    })?;
    if !out.status.success() {
        remove_file_if_exists(archive, "partial WDA archive");
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let detail = if err.is_empty() {
            format!("curl exited with {}", out.status)
        } else {
            err
        };
        tracing::warn!("wda: download failed: {detail}");
        return Err(WdaFailure::DownloadFailed(detail));
    }
    Ok(())
}

/// Checks `archive` against the pinned SHA-256; removes it on failure.
fn verify_archive(archive: &Path) -> Result<(), WdaFailure> {
    let hash_out = crate::phone::run_cmd_with_timeout(
        Path::new("/usr/bin/shasum"),
        &["-a", "256", &archive.to_string_lossy()],
        Duration::from_secs(10),
    )
    .map_err(|e| {
        remove_file_if_exists(archive, "unverified WDA archive");
        tracing::warn!("wda: shasum invocation failed: {e}");
        WdaFailure::DownloadFailed(e)
    })?;
    if !hash_out.status.success() {
        remove_file_if_exists(archive, "unverified WDA archive");
        let err = String::from_utf8_lossy(&hash_out.stderr).trim().to_string();
        let detail = if err.is_empty() {
            format!("shasum exited with {}", hash_out.status)
        } else {
            format!("shasum failed ({}): {err}", hash_out.status)
        };
        tracing::warn!("wda: {detail}");
        return Err(WdaFailure::DownloadFailed(detail));
    }
    let got = String::from_utf8_lossy(&hash_out.stdout)
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_string();
    if got != WDA_TARBALL_SHA256 {
        remove_file_if_exists(archive, "corrupt WDA archive");
        tracing::warn!(
            "wda: SHA-256 mismatch for WebDriverAgent v{WDA_VERSION}: expected {WDA_TARBALL_SHA256}, got {got}"
        );
        return Err(WdaFailure::DownloadFailed(format!(
            "SHA-256 mismatch for WebDriverAgent v{WDA_VERSION}"
        )));
    }
    Ok(())
}

pub(super) fn detect_xcode() -> bool {
    xcode::full_xcode().is_some()
}

pub(super) fn detect_team_id() -> Option<String> {
    if let Ok(team) = std::env::var("AGENTSCREEN_WDA_TEAM")
        && !team.trim().is_empty()
    {
        return Some(team.trim().to_string());
    }
    let out = match crate::phone::run_cmd_with_timeout(
        Path::new("/usr/bin/security"),
        &["find-identity", "-v", "-p", "codesigning"],
        Duration::from_secs(3),
    ) {
        Ok(out) => out,
        Err(err) => {
            tracing::warn!("wda: security find-identity failed: {err}");
            return None;
        }
    };
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        tracing::warn!(
            "wda: security find-identity exited with {} ({})",
            out.status,
            stderr.trim()
        );
        return None;
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    parse_signing_identities(&stdout)
        .into_iter()
        .next()
        .map(|id| id.team_id)
}
