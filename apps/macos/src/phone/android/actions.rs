//! A `PhoneAction` as `adb shell` commands, one process per input event.

use super::adb_exec::{run_adb_transport, run_adb_transport_checked, shell_arg};
use super::devices::parse_wm_size;
use super::{ADB_ASCII_CHUNK_LEN, CMD_TIMEOUT};
use crate::phone::PhoneAction;
use agent_screen_model::phone::{
    AndroidLaunch, PhoneInfo, adb_ascii_chunks, android_launch_target,
};
use agent_screen_model::phone_caps::android_keycode;
use base64::Engine;
use std::time::Duration;

fn check_generation(phone_id: &str, expected_gen: u64) -> Result<(), String> {
    if crate::phone::hub::route_generation(phone_id) != expected_gen {
        return Err("the phone is no longer available".into());
    }
    Ok(())
}

fn adb_checked(
    info: &PhoneInfo,
    expected_gen: u64,
    args: &[&str],
    timeout: Duration,
) -> Result<Vec<u8>, String> {
    let (transport, adb_epoch) =
        crate::phone::hub::verified_transport_at_generation(&info.id, expected_gen)?;
    run_adb_transport_checked(&transport, adb_epoch, args, timeout)
}

/// `action` through `adb shell` commands, one process per input event.
pub(super) fn perform_adb(
    info: &PhoneInfo,
    action: &PhoneAction,
    expected_gen: u64,
    note: &mut Option<String>,
    apps: &mut Option<Vec<String>>,
) -> Result<(), String> {
    check_generation(&info.id, expected_gen)?;
    let px = |(x, y): (f64, f64)| (x.round().to_string(), y.round().to_string());
    let swipe = |from, to, dur: u64| {
        let ((x1, y1), (x2, y2)) = (px(from), px(to));
        let dur = dur.to_string();
        adb_checked(
            info,
            expected_gen,
            &["shell", "input", "swipe", &x1, &y1, &x2, &y2, &dur],
            CMD_TIMEOUT,
        )
        .map(drop)
    };
    match action {
        PhoneAction::Tap(at) => {
            let (xs, ys) = px(*at);
            adb_checked(
                info,
                expected_gen,
                &["shell", "input", "tap", &xs, &ys],
                CMD_TIMEOUT,
            )?;
        }
        PhoneAction::DoubleTap(at) => {
            let (xs, ys) = px(*at);
            adb_checked(
                info,
                expected_gen,
                &["shell", "input", "tap", &xs, &ys],
                CMD_TIMEOUT,
            )?;
            std::thread::sleep(Duration::from_millis(60));
            adb_checked(
                info,
                expected_gen,
                &["shell", "input", "tap", &xs, &ys],
                CMD_TIMEOUT,
            )?;
        }
        PhoneAction::LongPress { at, duration_ms } => {
            swipe(*at, *at, duration_ms.unwrap_or(700).clamp(300, 5000))?;
        }
        PhoneAction::Swipe {
            from,
            to,
            duration_ms,
        } => swipe(*from, *to, duration_ms.unwrap_or(300).clamp(50, 5000))?,
        PhoneAction::Scroll(scroll) => {
            let screen = scroll_screen_size(info, expected_gen)?;
            let (from, to, dur) = scroll.to_swipe(5, screen);
            swipe(from, to, dur)?;
        }
        PhoneAction::Type(text) => *note = type_text(info, expected_gen, text)?,
        PhoneAction::Key(key) => {
            let code = android_keycode(*key)
                .ok_or_else(|| format!("key {} has no Android keycode", key.as_str()))?
                .to_string();
            adb_checked(
                info,
                expected_gen,
                &["shell", "input", "keyevent", &code],
                CMD_TIMEOUT,
            )?;
        }
        PhoneAction::LaunchApp(app) => launch_app(info, expected_gen, app)?,
        PhoneAction::OpenUrl(url) => {
            let quoted = shell_arg(url)?;
            adb_checked(
                info,
                expected_gen,
                &[
                    "shell",
                    "am",
                    "start",
                    "-a",
                    "android.intent.action.VIEW",
                    "-d",
                    &quoted,
                ],
                CMD_TIMEOUT,
            )?;
        }
        PhoneAction::ListApps => {
            let out = adb_checked(
                info,
                expected_gen,
                &["shell", "pm", "list", "packages", "-3"],
                CMD_TIMEOUT,
            )?;
            let mut list: Vec<String> = String::from_utf8_lossy(&out)
                .lines()
                .filter_map(|l| l.trim().strip_prefix("package:").map(String::from))
                .collect();
            list.sort();
            *apps = Some(list);
        }
    }
    Ok(())
}

/// Resolve the phone's screen size for scroll-to-swipe conversion, probing
/// `wm size` once if discovery has not cached dimensions yet.
fn scroll_screen_size(info: &PhoneInfo, expected_gen: u64) -> Result<(u32, u32), String> {
    if info.screen_size.0 > 0 && info.screen_size.1 > 0 {
        return Ok(info.screen_size);
    }
    let serial = &info.serial;
    match adb_checked(
        info,
        expected_gen,
        &["shell", "wm", "size"],
        Duration::from_secs(3),
    ) {
        Ok(bytes) => Ok(parse_wm_size(&bytes).unwrap_or_else(|| {
            tracing::warn!(
                "android {serial}: could not parse wm size; falling back to 1080x2400 for scroll"
            );
            (1080, 2400)
        })),
        Err(err) => {
            check_generation(&info.id, expected_gen)?;
            tracing::warn!(
                "android {serial}: screen size unknown and wm size probe failed ({err}); falling back to 1080x2400 for scroll"
            );
            Ok((1080, 2400))
        }
    }
}

/// Start `app` (a package or `package/activity` component) on the phone.
fn launch_app(info: &PhoneInfo, expected_gen: u64, app: &str) -> Result<(), String> {
    // `adb shell` hands its joined arguments to the phone's `sh`, so the
    // target is validated and quoted before it gets there.
    match android_launch_target(app)? {
        AndroidLaunch::Component(component) => {
            let quoted = shell_arg(&component)?;
            adb_checked(
                info,
                expected_gen,
                &["shell", "am", "start", "-n", &quoted],
                CMD_TIMEOUT,
            )?;
        }
        AndroidLaunch::Package(package) => {
            let quoted = shell_arg(&package)?;
            adb_checked(
                info,
                expected_gen,
                &[
                    "shell",
                    "monkey",
                    "-p",
                    &quoted,
                    "-c",
                    "android.intent.category.LAUNCHER",
                    "1",
                ],
                CMD_TIMEOUT,
            )?;
        }
    }
    Ok(())
}

/// Check whether `cmd clipboard set` actually updated the clipboard.
///
/// Stock AOSP `ClipboardService` lacks `onShellCommand()`, so `cmd clipboard set`
/// writes `"No shell command implementation."` to stderr and still exits `0`.
/// Reject any error output across both stdout and stderr so we never fire
/// `KEYCODE_PASTE` against whatever stale secret/OTP was already on the clipboard.
fn clipboard_set_succeeded(success: bool, stdout: &[u8], stderr: &[u8]) -> bool {
    if !success {
        return false;
    }
    for stream in [stdout, stderr] {
        let lower = String::from_utf8_lossy(stream).to_ascii_lowercase();
        if lower.contains("no shell command implementation")
            || lower.contains("unknown command")
            || lower.contains("error")
            || lower.contains("exception")
            || lower.contains("can't find service")
            || lower.contains("cannot find service")
            || lower.contains("inaccessible or not found")
        {
            return false;
        }
    }
    true
}

fn type_text(info: &PhoneInfo, expected_gen: u64, text: &str) -> Result<Option<String>, String> {
    let serial = &info.serial;
    if let Some(chunks) = adb_ascii_chunks(text, ADB_ASCII_CHUNK_LEN) {
        // Send bounded bursts to avoid character drops on long `adb shell input text`
        // calls (midscene #2056).
        for (i, chunk) in chunks.iter().enumerate() {
            if i > 0 {
                std::thread::sleep(Duration::from_millis(30));
            }
            adb_checked(
                info,
                expected_gen,
                &["shell", "input", "text", chunk],
                CMD_TIMEOUT,
            )?;
        }
        return Ok(None);
    }
    // Non-ASCII (e.g. Chinese), `%`, or multiline: check if ADBKeyboard is ALREADY
    // the active IME before broadcasting (never switch the user's IME, avoiding
    // Open-AutoGLM #429 where an interrupted session leaves the phone without a keyboard).
    match adb_checked(
        info,
        expected_gen,
        &["shell", "settings", "get", "secure", "default_input_method"],
        Duration::from_secs(2),
    ) {
        Ok(ime)
            if String::from_utf8_lossy(&ime)
                .to_ascii_lowercase()
                .contains("adbkeyboard") =>
        {
            let encoded = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
            match adb_checked(
                info,
                expected_gen,
                &[
                    "shell",
                    "am",
                    "broadcast",
                    "-a",
                    "ADB_INPUT_B64",
                    "--es",
                    "msg",
                    &encoded,
                ],
                CMD_TIMEOUT,
            ) {
                Ok(out) => {
                    let s = String::from_utf8_lossy(&out);
                    if s.contains("result=0") || s.contains("Broadcast completed") {
                        return Ok(None);
                    }
                    tracing::warn!(
                        "android {serial}: ADBKeyboard broadcast did not confirm completion ({:?}); falling back to cmd clipboard",
                        s.trim()
                    );
                }
                Err(err) => {
                    check_generation(&info.id, expected_gen)?;
                    tracing::warn!(
                        "android {serial}: ADBKeyboard broadcast failed ({err}); falling back to cmd clipboard"
                    );
                }
            }
        }
        Ok(_) => {}
        Err(err) => {
            check_generation(&info.id, expected_gen)?;
            tracing::warn!(
                "android {serial}: failed to query active IME before non-ASCII type ({err}); falling back to cmd clipboard"
            );
        }
    }
    // Fallback: set clipboard via `cmd clipboard` (Android 13+) and send KEYCODE_PASTE (279).
    // Newlines and tabs stay literal inside single quotes; other control
    // characters (NUL, escape) are refused before they reach the phone's shell.
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    if text
        .chars()
        .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        return Err("text has control characters the phone's shell cannot take".into());
    }
    let (transport, adb_epoch) =
        crate::phone::hub::verified_transport_at_generation(&info.id, expected_gen)?;
    let cmd = format!("cmd clipboard set '{}'", text.replace('\'', "'\\''"));
    match run_adb_transport(&transport, adb_epoch, &["shell", &cmd], CMD_TIMEOUT) {
        Ok(out) if clipboard_set_succeeded(out.status.success(), &out.stdout, &out.stderr) => {
            tracing::warn!(
                "android {serial}: scrcpy unavailable for non-ASCII text; pasting via Android cmd clipboard"
            );
            adb_checked(
                info,
                expected_gen,
                &["shell", "input", "keyevent", "279"],
                CMD_TIMEOUT,
            )?;
            Ok(Some("Typed text via Android clipboard paste.".to_string()))
        }
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let detail = if !stderr.is_empty() {
                stderr
            } else if !stdout.is_empty() {
                stdout
            } else {
                format!("exit {}", out.status)
            };
            tracing::warn!("android {serial}: cmd clipboard set failed ({detail})");
            Err(format!(
                "Android `input text` only supports ASCII without '%', and `cmd clipboard set` failed ({detail}); keep the Viewer open for scrcpy clipboard paste, install ADBKeyboard, or use Android 13+ clipboard support."
            ))
        }
        Err(err) => {
            tracing::warn!("android {serial}: cmd clipboard set failed to run: {err}");
            Err(format!(
                "Android `input text` only supports ASCII without '%', and `cmd clipboard set` failed ({err})."
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_cmd_rejects_unimplemented_stderr() {
        assert!(clipboard_set_succeeded(true, b"", b""));
        assert!(!clipboard_set_succeeded(false, b"", b""));
        assert!(!clipboard_set_succeeded(
            true,
            b"",
            b"No shell command implementation.\n"
        ));
        assert!(!clipboard_set_succeeded(
            true,
            b"No shell command implementation.\n",
            b""
        ));
        assert!(!clipboard_set_succeeded(
            true,
            b"",
            b"Unknown command: set\n"
        ));
        assert!(!clipboard_set_succeeded(
            true,
            b"Error: permission denied\n",
            b""
        ));
        assert!(!clipboard_set_succeeded(
            true,
            b"",
            b"cmd: Can't find service: clipboard\n"
        ));
    }
}
