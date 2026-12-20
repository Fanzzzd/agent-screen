//! Android rules: `adb shell` text escaping and quoting, launch targets,
//! and which `adb` binary to use and what its errors mean.

/// Escape ASCII text for `adb shell input text`.
///
/// Returns `None` for non-ASCII text, control/newline characters, or strings
/// containing `%` (Android's `input text` expands `%s` after shell unescaping,
/// mangling literal `%` characters; callers fall back to IME/clipboard paste).
#[cfg(not(test))]
use crate::prelude::*;
pub fn adb_escape_ascii(text: &str) -> Option<String> {
    if !text.is_ascii() {
        return None;
    }
    let mut out = String::with_capacity(text.len() + 8);
    for ch in text.chars() {
        match ch {
            ' ' => out.push_str("%s"),
            '%' => return None,
            '\\' | '"' | '\'' | '$' | '`' | '&' | ';' | '(' | ')' | '<' | '>' | '|' | '*' | '?'
            | '~' | '#' | '{' | '}' | '[' | ']' => {
                out.push('\\');
                out.push(ch);
            }
            '\n' | '\r' | '\t' => return None,
            c if c.is_ascii_control() => return None,
            c => out.push(c),
        }
    }
    Some(out)
}

/// Split ASCII text into bounded escaped bursts for `adb shell input text` so
/// long strings do not drop characters in Android's input queue (midscene #2056).
pub fn adb_ascii_chunks(text: &str, max_chars: usize) -> Option<Vec<String>> {
    if text.is_empty() {
        return Some(Vec::new());
    }
    if !text.is_ascii() {
        return None;
    }
    let step = max_chars.max(1);
    let mut chunks = Vec::new();
    let mut start = 0;
    while start < text.len() {
        let end = (start + step).min(text.len());
        chunks.push(adb_escape_ascii(&text[start..end])?);
        start = end;
    }
    Some(chunks)
}

/// Quote one argument for the POSIX `sh` that `adb shell` runs on the phone.
///
/// `adb shell` joins its arguments with spaces and hands the line to `sh`, so
/// every agent-supplied argument must be single-quoted. Returns `None` for NUL
/// or other control characters, which have no business in a package name or
/// URL and could end the command early.
pub fn sh_single_quote(arg: &str) -> Option<String> {
    if arg.chars().any(char::is_control) {
        return None;
    }
    Some(format!("'{}'", arg.replace('\'', "'\\''")))
}

/// What `launch_app` starts on an Android phone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AndroidLaunch {
    /// `package/activity`, started with `am start -n`.
    Component(String),
    /// A package name, started through its launcher intent with `monkey -p`.
    Package(String),
}

fn is_android_package(s: &str) -> bool {
    !s.is_empty()
        && s.split('.').all(|part| {
            part.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
                && part.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        })
}

fn is_android_class(s: &str) -> bool {
    let s = s.strip_prefix('.').unwrap_or(s);
    !s.is_empty()
        && s.split('.').all(|part| {
            part.chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '_' || c == '$')
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
        })
}

/// Where an `adb` binary came from. System/user `adb` takes precedence over
/// the app's bundled copy so Agent Screen shares the user's running port-5037
/// daemon (Android Studio / Homebrew) without killing it on a version mismatch,
/// while users without `adb` installed use the bundled copy seamlessly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdbSource {
    Env,
    System,
    Bundled,
    DevTarget,
}

impl AdbSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Env => "env",
            Self::System => "system",
            Self::Bundled => "bundled",
            Self::DevTarget => "dev_target",
        }
    }
}

/// Whether `exe_path` points to a binary inside a macOS `.app` bundle
/// (`.../Contents/MacOS/<exe>`), where a bundled sibling `adb` / resource
/// helper is expected to exist.
pub fn is_app_bundle_exe_path(exe_path: &str) -> bool {
    let lower = exe_path.to_ascii_lowercase();
    lower.contains(".app/contents/macos/")
}

/// Build an actionable warning when an explicit `ADB` override or a macOS
/// `.app` bundle's bundled `adb` is missing or unusable, naming the fallback
/// candidate that was selected (if any). Returns `None` when resolution is
/// healthy (including bare `cargo run` / `cargo test` outside an `.app`).
pub fn adb_resolution_warning(
    env_error: Option<(&str, &str)>,
    bundled_error: Option<(&str, &str)>,
    selected: Option<(AdbSource, &str)>,
) -> Option<String> {
    let mut parts = Vec::new();
    if let Some((path, reason)) = env_error {
        parts.push(format!("ADB override {path:?} is unusable ({reason})"));
    }
    if let Some((path, reason)) = bundled_error {
        parts.push(format!("bundled adb at {path:?} is unusable ({reason})"));
    }
    if parts.is_empty() {
        return None;
    }
    let fallback = match selected {
        Some((src, path)) => format!("falling back to {} adb at {path:?}", src.as_str()),
        None => "no working adb binary found".to_string(),
    };
    Some(format!("adb: {}; {fallback}", parts.join("; ")))
}

/// Extract an ADB port-5037 server version conflict line from `adb` stdout/stderr
/// (for example `adb server version (40) doesn't match this client (41); killing...`).
pub fn adb_server_version_mismatch_line(stdout: &str, stderr: &str) -> Option<String> {
    for stream in [stderr, stdout] {
        for line in stream.lines() {
            let trimmed = line.trim();
            let lower = trimmed.to_ascii_lowercase();
            if lower.contains("adb server version") && lower.contains("doesn't match") {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

/// Whether an `adb` error indicates a transport, daemon, or device-availability
/// failure where retrying an alternate on-device command (such as raw
/// `screencap` or temp-file `uiautomator dump`) would only double latency and
/// mask the root cause.
pub fn is_adb_transport_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("timed out")
        || lower.contains("adb not found")
        || lower.contains("failed to start adb")
        || lower.contains("device offline")
        || lower.contains("device unauthorized")
        || lower.contains("device still authorizing")
        || lower.contains("not found") && lower.contains("device")
        || lower.contains("no devices/emulators found")
        || lower.contains("insufficient permissions")
        || lower.contains("cannot connect to daemon")
        || lower.contains("failed to check server version")
        || lower.contains("closed") && lower.contains("protocol fault")
}

/// Whether an `adb disconnect` error merely means the wireless target was
/// already disconnected.
pub fn is_adb_not_connected_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("no such device")
}

/// Pick the best existing `adb` candidate in priority order: explicit `ADB`
/// env override, existing system/SDK install, bundled binary inside
/// `Agent Screen.app`, then dev `target/` fallback.
pub fn select_adb_candidate<T>(candidates: &[(AdbSource, Option<T>)]) -> Option<(AdbSource, &T)> {
    for priority in [
        AdbSource::Env,
        AdbSource::System,
        AdbSource::Bundled,
        AdbSource::DevTarget,
    ] {
        if let Some((_, Some(val))) = candidates
            .iter()
            .find(|(src, opt)| *src == priority && opt.is_some())
        {
            return Some((priority, val));
        }
    }
    None
}

/// Structured Android setup blocker parsed from a device's `status_note` so
/// the Viewer can show state-specific guidance and one-click recovery actions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AndroidSetupKind {
    Unauthorized,
    Offline,
    Other,
}

pub fn classify_android_setup(status_note: Option<&str>) -> AndroidSetupKind {
    let Some(note) = status_note else {
        return AndroidSetupKind::Other;
    };
    let lower = note.to_ascii_lowercase();
    if lower.contains("usb debugging") || lower.contains("unauthorized") {
        AndroidSetupKind::Unauthorized
    } else if lower.contains("offline") {
        AndroidSetupKind::Offline
    } else {
        AndroidSetupKind::Other
    }
}

/// Validate an Android `launch_app` target: a package name (`com.example.app`)
/// or a component (`com.example.app/.MainActivity`). Anything else is refused
/// before it reaches the phone's shell.
pub fn android_launch_target(app: &str) -> Result<AndroidLaunch, String> {
    let app = app.trim();
    match app.split_once('/') {
        Some((pkg, class)) if is_android_package(pkg) && is_android_class(class) => {
            Ok(AndroidLaunch::Component(app.to_string()))
        }
        None if is_android_package(app) => Ok(AndroidLaunch::Package(app.to_string())),
        _ => Err(format!(
            "invalid Android app {app:?}: use a package name (com.example.app) or a component (com.example.app/.MainActivity)"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adb_candidate_prefers_env_then_system_then_bundled() {
        let all = [
            (
                AdbSource::Bundled,
                Some("/Applications/Agent Screen.app/Contents/MacOS/adb"),
            ),
            (AdbSource::System, Some("/opt/homebrew/bin/adb")),
            (AdbSource::Env, Some("/custom/adb")),
        ];
        assert_eq!(
            select_adb_candidate(&all),
            Some((AdbSource::Env, &"/custom/adb"))
        );

        let sys_and_bundled = [
            (AdbSource::Env, None),
            (AdbSource::Bundled, Some("/app/adb")),
            (AdbSource::System, Some("/opt/homebrew/bin/adb")),
        ];
        assert_eq!(
            select_adb_candidate(&sys_and_bundled),
            Some((AdbSource::System, &"/opt/homebrew/bin/adb"))
        );

        let bundled_only = [
            (AdbSource::Env, None),
            (AdbSource::System, None),
            (AdbSource::Bundled, Some("/app/adb")),
        ];
        assert_eq!(
            select_adb_candidate(&bundled_only),
            Some((AdbSource::Bundled, &"/app/adb"))
        );
    }

    #[test]
    fn android_setup_kind_distinguishes_unauthorized_and_offline() {
        assert_eq!(
            classify_android_setup(Some(
                "Unlock the Android device and accept the USB debugging prompt."
            )),
            AndroidSetupKind::Unauthorized
        );
        assert_eq!(
            classify_android_setup(Some(
                "Android device is offline; reconnect USB or restart adb."
            )),
            AndroidSetupKind::Offline
        );
        assert_eq!(classify_android_setup(None), AndroidSetupKind::Other);
    }

    #[test]
    fn adb_ascii_escaping_handles_spaces_rejects_percent_and_chunks_long_text() {
        assert_eq!(
            adb_escape_ascii("hello world!").as_deref(),
            Some("hello%sworld!")
        );
        assert_eq!(adb_escape_ascii("a&b$c").as_deref(), Some("a\\&b\\$c"));
        assert_eq!(adb_escape_ascii("100%sure"), None);
        assert_eq!(adb_escape_ascii("line1\nline2"), None);
        assert_eq!(adb_escape_ascii("你好"), None);

        // Regression (midscene #2056): long ASCII strings chunk cleanly.
        let long = "a".repeat(110);
        let chunks = adb_ascii_chunks(&long, 48).unwrap();
        assert_eq!(chunks.len(), 3);
        assert_eq!(chunks[0].len(), 48);
        assert_eq!(chunks[1].len(), 48);
        assert_eq!(chunks[2].len(), 14);
        assert_eq!(adb_ascii_chunks("discount 50% off", 48), None);
    }

    #[test]
    fn sh_single_quote_keeps_metacharacters_literal_and_rejects_control() {
        assert_eq!(
            sh_single_quote("https://a.test/?x=1&y=2").as_deref(),
            Some("'https://a.test/?x=1&y=2'")
        );
        assert_eq!(
            sh_single_quote("a'; reboot; '").as_deref(),
            Some(r"'a'\''; reboot; '\'''")
        );
        assert_eq!(sh_single_quote("$(id)`id`").as_deref(), Some("'$(id)`id`'"));
        assert_eq!(sh_single_quote("a\0b"), None);
        assert_eq!(sh_single_quote("a\nb"), None);
        assert_eq!(sh_single_quote("a\u{1b}b"), None);
    }

    #[test]
    fn android_launch_target_accepts_packages_and_components_only() {
        assert_eq!(
            android_launch_target("com.android.settings"),
            Ok(AndroidLaunch::Package("com.android.settings".into()))
        );
        assert_eq!(
            android_launch_target("com.example.app/.MainActivity"),
            Ok(AndroidLaunch::Component(
                "com.example.app/.MainActivity".into()
            ))
        );
        assert_eq!(
            android_launch_target("com.example/com.example.ui.Main$Inner"),
            Ok(AndroidLaunch::Component(
                "com.example/com.example.ui.Main$Inner".into()
            ))
        );
        for bad in [
            "",
            "com.app; reboot",
            "com.app&&id",
            "com..app",
            "1com.app",
            "com.app/",
            "com.app/.Main Activity",
            "com.app/.Main/x",
            "com.a\npp",
            "$(id)",
        ] {
            assert!(
                android_launch_target(bad).is_err(),
                "{bad:?} must be refused"
            );
        }
    }

    #[test]
    fn adb_selection_prefers_env_then_system_then_bundled_then_dev() {
        let all = [
            (AdbSource::Bundled, Some("/app/Contents/MacOS/adb")),
            (AdbSource::System, Some("/opt/homebrew/bin/adb")),
            (AdbSource::DevTarget, Some("/repo/target/adb")),
            (AdbSource::Env, Some("/custom/adb")),
        ];
        assert_eq!(
            select_adb_candidate(&all),
            Some((AdbSource::Env, &"/custom/adb"))
        );

        let system_and_bundled = [
            (AdbSource::Env, None),
            (AdbSource::Bundled, Some("/app/Contents/MacOS/adb")),
            (AdbSource::System, Some("/opt/homebrew/bin/adb")),
        ];
        assert_eq!(
            select_adb_candidate(&system_and_bundled),
            Some((AdbSource::System, &"/opt/homebrew/bin/adb"))
        );

        let bundled_only = [
            (AdbSource::Env, None),
            (AdbSource::System, None),
            (AdbSource::Bundled, Some("/app/Contents/MacOS/adb")),
            (AdbSource::DevTarget, Some("/repo/target/adb")),
        ];
        assert_eq!(
            select_adb_candidate(&bundled_only),
            Some((AdbSource::Bundled, &"/app/Contents/MacOS/adb"))
        );
    }

    #[test]
    fn android_setup_classifies_unauthorized_offline_and_other() {
        assert_eq!(
            classify_android_setup(Some(
                "Unlock the Android device and accept the USB debugging prompt."
            )),
            AndroidSetupKind::Unauthorized
        );
        assert_eq!(
            classify_android_setup(Some(
                "Android device is offline; reconnect USB or restart adb."
            )),
            AndroidSetupKind::Offline
        );
        assert_eq!(classify_android_setup(None), AndroidSetupKind::Other);
    }

    #[test]
    fn adb_resolution_warning_flags_broken_bundle_and_env_override() {
        assert!(is_app_bundle_exe_path(
            "/Applications/Agent Screen.app/Contents/MacOS/AgentScreen"
        ));
        assert!(!is_app_bundle_exe_path(
            "/Users/dev/repo/target/debug/AgentScreen"
        ));

        assert_eq!(
            adb_resolution_warning(None, None, Some((AdbSource::Bundled, "/app/adb"))),
            None
        );

        let bundle_fallback = adb_resolution_warning(
            None,
            Some((
                "/Applications/Agent Screen.app/Contents/MacOS/adb",
                "not found",
            )),
            Some((AdbSource::System, "/opt/homebrew/bin/adb")),
        )
        .expect("missing bundled adb must warn");
        assert!(bundle_fallback.contains("bundled adb"));
        assert!(bundle_fallback.contains("not found"));
        assert!(bundle_fallback.contains("falling back to system adb"));
        assert!(bundle_fallback.contains("/opt/homebrew/bin/adb"));

        let env_and_none = adb_resolution_warning(Some(("/bad/adb", "not executable")), None, None)
            .expect("invalid ADB override must warn");
        assert!(env_and_none.contains("ADB override"));
        assert!(env_and_none.contains("no working adb binary found"));
    }

    #[test]
    fn adb_error_classifiers_detect_version_mismatch_transport_and_disconnect() {
        assert_eq!(
            adb_server_version_mismatch_line(
                "",
                "adb server version (40) doesn't match this client (41); killing...\n* daemon started successfully\n"
            )
            .as_deref(),
            Some("adb server version (40) doesn't match this client (41); killing...")
        );
        assert_eq!(
            adb_server_version_mismatch_line("List of devices attached\n", ""),
            None
        );

        for err in [
            "adb timed out after 8s",
            "error: device 'SER1' not found",
            "error: device offline",
            "error: device unauthorized.",
            "failed to start adb: Permission denied",
            "cannot connect to daemon at tcp:5037: Connection refused",
        ] {
            assert!(
                is_adb_transport_error(err),
                "expected transport error: {err}"
            );
        }
        for non_transport in [
            "android screencap did not return a valid PNG",
            "ERROR: could not get idle state.",
            "uiautomator: not found",
        ] {
            assert!(
                !is_adb_transport_error(non_transport),
                "unexpected transport classification: {non_transport}"
            );
        }

        assert!(is_adb_not_connected_error(
            "error: no such device '10.0.0.2:5555'"
        ));
        assert!(!is_adb_not_connected_error("adb timed out after 5s"));
    }
}
