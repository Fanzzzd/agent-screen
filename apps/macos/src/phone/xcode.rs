//! Cached full-Xcode detection that never triggers clean-Mac Command Line Tools
//! stub dialogs.
//!
//! `/usr/bin/xcode-select` is a stock macOS binary that exits cleanly when no
//! developer directory is selected, unlike `/usr/bin/xcrun` which can trigger
//! the macOS "install command line developer tools" modal on a clean Mac.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const CACHE_TTL: Duration = Duration::from_secs(10);
const XCODE_SELECT_TIMEOUT: Duration = Duration::from_secs(2);

type XcodeCacheEntry = (Instant, Option<PathBuf>);

fn cache() -> &'static Mutex<Option<XcodeCacheEntry>> {
    static CACHE: OnceLock<Mutex<Option<XcodeCacheEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

/// Test-only switch (`AGENTSCREEN_NO_XCODE=1` on the `e2e` instance) used by
/// clean-Mac simulations to hide local Xcode completely.
pub(crate) fn no_xcode_override() -> bool {
    agent_screen_mcp::endpoint::instance().as_deref() == Some("e2e")
        && std::env::var_os("AGENTSCREEN_NO_XCODE").is_some_and(|v| v == "1")
}

fn validate_developer_dir(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains("CommandLineTools") {
        return None;
    }
    let dir = PathBuf::from(trimmed);
    dir.join("usr/bin/xcodebuild").is_file().then_some(dir)
}

/// Return the active full Xcode developer directory (for example
/// `/Applications/Xcode.app/Contents/Developer`), cached for 10 s.
///
/// Returns `None` immediately when `AGENTSCREEN_NO_XCODE=1` is active on the
/// `e2e` instance, or when only Command Line Tools / no Xcode are selected.
pub(crate) fn full_xcode() -> Option<PathBuf> {
    if no_xcode_override() {
        return None;
    }
    {
        let guard = cache()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((at, ref found)) = *guard
            && at.elapsed() < CACHE_TTL
        {
            return found.clone();
        }
    }
    let found = probe_xcode_select();
    *cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((Instant::now(), found.clone()));
    found
}

/// Non-blocking estimate of whether full Xcode is installed, safe for UI
/// threads. Honors `AGENTSCREEN_NO_XCODE=1` on `e2e`, uses the cached probe
/// result once populated, and otherwise performs one stat check.
pub(crate) fn cached_has_xcode() -> bool {
    if no_xcode_override() {
        return false;
    }
    if let Some((_, ref found)) = *cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
    {
        return found.is_some();
    }
    Path::new("/Applications/Xcode.app/Contents/Developer/usr/bin/xcodebuild").is_file()
}

fn probe_xcode_select() -> Option<PathBuf> {
    let out = match super::exec::run_cmd_with_timeout(
        Path::new("/usr/bin/xcode-select"),
        &["-p"],
        XCODE_SELECT_TIMEOUT,
    ) {
        Ok(out) => out,
        Err(err) => {
            log::warn!("xcode: xcode-select -p failed: {err}");
            return None;
        }
    };
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        log::debug!(
            "xcode: xcode-select -p exited with {} ({})",
            out.status,
            stderr.trim()
        );
        return None;
    }
    let dev_dir = String::from_utf8_lossy(&out.stdout);
    validate_developer_dir(&dev_dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_developer_dir_rejects_empty_and_clt() {
        assert_eq!(validate_developer_dir(""), None);
        assert_eq!(validate_developer_dir("   \n"), None);
        assert_eq!(
            validate_developer_dir("/Library/Developer/CommandLineTools"),
            None
        );
        assert_eq!(validate_developer_dir("/var/empty"), None);
    }
}
