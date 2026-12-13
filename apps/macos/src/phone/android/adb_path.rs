//! Finding the `adb` binary: `ADB`, a system or SDK install, then the bundled one.

use super::warn_throttle;
use agent_screen_model::phone::{
    AdbSource, adb_resolution_warning, is_app_bundle_exe_path, select_adb_candidate,
};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};

pub(crate) fn check_executable_file(path: &Path) -> Result<(), String> {
    let meta = std::fs::metadata(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => "not found".to_string(),
        _ => e.to_string(),
    })?;
    if !meta.is_file() {
        return Err("not a regular file".to_string());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode();
        if mode & 0o111 == 0 {
            return Err(format!("not executable (mode {mode:#o})"));
        }
    }
    Ok(())
}

pub(crate) fn is_executable_file(path: &Path) -> bool {
    check_executable_file(path).is_ok()
}

enum BundledAdbProbe {
    Found(PathBuf),
    MissingInBundle { expected: PathBuf, reason: String },
    NotInBundle,
}

fn probe_bundled_adb() -> BundledAdbProbe {
    let mut bundle_candidate: Option<PathBuf> = None;
    if let Some(exe) = objc2_foundation::NSBundle::mainBundle().executablePath() {
        let exe_str = exe.to_string();
        let candidate = PathBuf::from(&exe_str).with_file_name("adb");
        if is_executable_file(&candidate) {
            return BundledAdbProbe::Found(candidate);
        }
        if is_app_bundle_exe_path(&exe_str) {
            bundle_candidate = Some(candidate);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        let candidate = exe.with_file_name("adb");
        if is_executable_file(&candidate) {
            return BundledAdbProbe::Found(candidate);
        }
        if bundle_candidate.is_none() && is_app_bundle_exe_path(&exe.to_string_lossy()) {
            bundle_candidate = Some(candidate);
        }
    }
    if let Some(expected) = bundle_candidate {
        let reason = check_executable_file(&expected)
            .err()
            .unwrap_or_else(|| "not executable".to_string());
        BundledAdbProbe::MissingInBundle { expected, reason }
    } else {
        BundledAdbProbe::NotInBundle
    }
}

/// Locate the `adb` binary and report where it came from.
///
/// Prefers explicit `ADB`, then an existing system/SDK install (so we share
/// Android Studio's or Homebrew's running port-5037 daemon without a version
/// mismatch), and falls back to the `adb` bundled inside `Agent Screen.app`
/// (`Contents/MacOS/adb`) or `target/` for bare `cargo run`.
///
/// Logs a deduplicated warning if an explicit `ADB` override or a macOS `.app`
/// bundle's `Contents/MacOS/adb` is missing or not executable.
pub(super) fn adb_resolved() -> Option<(AdbSource, PathBuf)> {
    let mut env_error: Option<(String, String)> = None;
    let env_bin = match std::env::var_os("ADB").filter(|s| !s.is_empty()) {
        Some(raw) => {
            let p = PathBuf::from(raw);
            match check_executable_file(&p) {
                Ok(()) => Some(p),
                Err(reason) => {
                    env_error = Some((p.display().to_string(), reason));
                    None
                }
            }
        }
        None => None,
    };

    let system_bin = find_system_adb();
    let mut bundled_error: Option<(String, String)> = None;
    let bundled_bin = match probe_bundled_adb() {
        BundledAdbProbe::Found(p) => Some(p),
        BundledAdbProbe::MissingInBundle { expected, reason } => {
            bundled_error = Some((expected.display().to_string(), reason));
            None
        }
        BundledAdbProbe::NotInBundle => None,
    };
    let dev_bin = {
        let p = PathBuf::from(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../target/adb-r37.0.0/adb"
        ));
        is_executable_file(&p).then_some(p)
    };

    let candidates = [
        (AdbSource::Env, env_bin),
        (AdbSource::System, system_bin),
        (AdbSource::Bundled, bundled_bin),
        (AdbSource::DevTarget, dev_bin),
    ];
    let resolved = select_adb_candidate(&candidates).map(|(src, path)| (src, path.clone()));

    let selected_str = resolved
        .as_ref()
        .map(|(src, p)| (*src, p.display().to_string()));
    if let Some(msg) = adb_resolution_warning(
        env_error.as_ref().map(|(p, r)| (p.as_str(), r.as_str())),
        bundled_error
            .as_ref()
            .map(|(p, r)| (p.as_str(), r.as_str())),
        selected_str.as_ref().map(|(s, p)| (*s, p.as_str())),
    ) {
        warn_throttle().warn("adb-resolve", &msg);
    } else {
        warn_throttle().clear("adb-resolve");
    }

    if let Some((src, ref path)) = resolved {
        static LAST_SELECTED: OnceLock<Mutex<Option<(AdbSource, PathBuf)>>> = OnceLock::new();
        let mut last = LAST_SELECTED
            .get_or_init(|| Mutex::new(None))
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if last.as_ref() != Some(&(src, path.clone())) {
            log::info!("adb: using {} adb at {}", src.as_str(), path.display());
            *last = Some((src, path.clone()));
        }
    }

    resolved
}

fn find_system_adb_in(
    path_var: Option<&OsStr>,
    android_home: Option<&OsStr>,
    android_sdk_root: Option<&OsStr>,
    home: Option<&OsStr>,
    extra_dirs: &[PathBuf],
) -> Option<PathBuf> {
    if let Some(path_var) = path_var {
        for dir in std::env::split_paths(path_var) {
            let candidate = dir.join("adb");
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }
    let mut candidates = Vec::new();
    for sdk in [android_home, android_sdk_root].into_iter().flatten() {
        if !sdk.is_empty() {
            candidates.push(PathBuf::from(sdk).join("platform-tools/adb"));
        }
    }
    if let Some(home) = home
        && !home.is_empty()
    {
        candidates.push(PathBuf::from(home).join("Library/Android/sdk/platform-tools/adb"));
    }
    candidates.extend(extra_dirs.iter().map(|d| d.join("adb")));
    candidates.into_iter().find(|p| is_executable_file(p))
}

fn find_system_adb() -> Option<PathBuf> {
    if agent_screen_mcp::endpoint::instance().as_deref() == Some("e2e")
        && std::env::var("AGENTSCREEN_NO_XCODE").ok().as_deref() == Some("1")
    {
        return None;
    }
    let path_var = std::env::var_os("PATH");
    let android_home = std::env::var_os("ANDROID_HOME");
    let android_sdk_root = std::env::var_os("ANDROID_SDK_ROOT");
    let home = std::env::var_os("HOME");
    let standard = [
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
    ];
    find_system_adb_in(
        path_var.as_deref(),
        android_home.as_deref(),
        android_sdk_root.as_deref(),
        home.as_deref(),
        &standard,
    )
}

/// Locate the `adb` binary (system install or bundled helper).
pub(crate) fn adb_path() -> Option<PathBuf> {
    adb_resolved().map(|(_, p)| p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn adb_candidate_skips_non_executable_and_checks_android_home() {
        use std::os::unix::fs::PermissionsExt;

        let root =
            std::env::temp_dir().join(format!("agent-screen-adb-test-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        let path_dir = root.join("bin");
        let sdk_home = root.join("sdk-home");
        let sdk_root = root.join("sdk-root");
        std::fs::create_dir_all(&path_dir).unwrap();
        std::fs::create_dir_all(sdk_home.join("platform-tools")).unwrap();
        std::fs::create_dir_all(sdk_root.join("platform-tools")).unwrap();

        let non_exec = path_dir.join("adb");
        std::fs::write(&non_exec, b"not executable").unwrap();
        std::fs::set_permissions(&non_exec, std::fs::Permissions::from_mode(0o644)).unwrap();

        let home_adb = sdk_home.join("platform-tools/adb");
        std::fs::write(&home_adb, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&home_adb, std::fs::Permissions::from_mode(0o755)).unwrap();

        let root_adb = sdk_root.join("platform-tools/adb");
        std::fs::write(&root_adb, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&root_adb, std::fs::Permissions::from_mode(0o755)).unwrap();

        // Skips non-executable PATH entry and resolves ANDROID_HOME.
        let found = find_system_adb_in(
            Some(path_dir.as_os_str()),
            Some(sdk_home.as_os_str()),
            Some(sdk_root.as_os_str()),
            None,
            &[],
        );
        assert_eq!(found, Some(home_adb));

        // Falls back to ANDROID_SDK_ROOT when ANDROID_HOME is absent.
        let found_root = find_system_adb_in(
            Some(path_dir.as_os_str()),
            None,
            Some(sdk_root.as_os_str()),
            None,
            &[],
        );
        assert_eq!(found_root, Some(root_adb));

        // When no system candidate is executable, select_adb_candidate falls back to Bundled.
        let none_system = find_system_adb_in(Some(path_dir.as_os_str()), None, None, None, &[]);
        assert_eq!(none_system, None);
        let bundled = PathBuf::from("/Applications/Agent Screen.app/Contents/MacOS/adb");
        let candidates = [
            (AdbSource::Env, None),
            (AdbSource::System, none_system),
            (AdbSource::Bundled, Some(bundled.clone())),
        ];
        assert_eq!(
            select_adb_candidate(&candidates),
            Some((AdbSource::Bundled, &bundled))
        );

        // check_executable_file reports specific failure reasons for diagnostics.
        assert_eq!(
            check_executable_file(&root.join("missing-adb")).unwrap_err(),
            "not found"
        );
        assert!(
            check_executable_file(&non_exec)
                .unwrap_err()
                .contains("not executable")
        );
        assert_eq!(
            check_executable_file(&path_dir).unwrap_err(),
            "not a regular file"
        );

        std::fs::remove_dir_all(&root).ok();
    }
}
