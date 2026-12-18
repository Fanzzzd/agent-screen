//! Android phone backend via ADB (USB, wireless TCP/IP, and Android Emulators).

use super::scrcpy::PerformOutcome;
use super::{ActionKind, ActionOutput, ActionRequest, PhoneShot, frame};
use agent_screen_model::phone::{
    AndroidLaunch, PhoneInfo, PhoneKey, PhonePlatform, adb_ascii_chunks, android_id,
    android_launch_target, scroll_to_swipe, sh_single_quote,
};
use agent_screen_model::phone_tree::{PhoneTree, parse_android_xml};
use base64::Engine;
use std::path::PathBuf;
use std::process::Output;
use std::time::Duration;

const CMD_TIMEOUT: Duration = Duration::from_secs(12);
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(8);
const ADB_ASCII_CHUNK_LEN: usize = 48;

/// Locate the `adb` binary in PATH or standard macOS/Android SDK locations.
pub fn adb_path() -> Option<PathBuf> {
    if let Some(env_path) = std::env::var_os("ADB").filter(|s| !s.is_empty()) {
        let p = PathBuf::from(env_path);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join("adb");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut candidates = vec![
        PathBuf::from("/opt/homebrew/bin/adb"),
        PathBuf::from("/usr/local/bin/adb"),
    ];
    if let Some(home) = home {
        candidates.insert(0, home.join("Library/Android/sdk/platform-tools/adb"));
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// Run an `adb` command with a hard wall-clock timeout and concurrent pipe
/// draining so a hung daemon or large screenshot never wedges Agent Screen.
fn run_adb(args: &[&str], timeout: Duration) -> Result<Output, String> {
    let bin = adb_path().ok_or_else(|| {
        "adb not found; install Android Platform Tools (brew install android-platform-tools)"
            .to_string()
    })?;
    super::run_cmd_with_timeout(&bin, args, timeout)
}

fn run_adb_checked(serial: &str, args: &[&str], timeout: Duration) -> Result<Vec<u8>, String> {
    let mut full = Vec::with_capacity(args.len() + 2);
    full.push("-s");
    full.push(serial);
    full.extend_from_slice(args);
    let out = run_adb(&full, timeout)?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let msg = if !stderr.is_empty() { stderr } else { stdout };
        return Err(if msg.is_empty() {
            format!("adb failed with status {}", out.status)
        } else {
            msg
        });
    }
    Ok(out.stdout)
}

/// Run `adb -s <serial> <args>`, failing on a non-zero exit.
pub(super) fn adb(serial: &str, args: &[&str], timeout: Duration) -> Result<Vec<u8>, String> {
    run_adb_checked(serial, args, timeout)
}

/// Quote an agent-supplied argument for the phone's `sh` (see `sh_single_quote`).
fn shell_arg(arg: &str) -> Result<String, String> {
    sh_single_quote(arg).ok_or_else(|| {
        "argument has NUL or control characters the phone's shell cannot take".to_string()
    })
}

/// Discover all connected Android devices and running emulators.
pub fn discover() -> Vec<PhoneInfo> {
    let Ok(out) = run_adb(&["devices", "-l"], Duration::from_secs(4)) else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut phones = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("List of devices") || trimmed.starts_with('*')
        {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(serial) = parts.next() else {
            continue;
        };
        let Some(state) = parts.next() else {
            continue;
        };
        let mut model = None;
        let mut device = None;
        for token in parts {
            if let Some(val) = token.strip_prefix("model:") {
                model = Some(val.replace('_', " "));
            } else if let Some(val) = token.strip_prefix("device:") {
                device = Some(val.to_string());
            }
        }
        let is_physical = !serial.starts_with("emulator-");
        let available = state == "device";
        let status_note = match state {
            "device" => None,
            "unauthorized" => {
                Some("Unlock the Android device and accept the USB debugging prompt.".to_string())
            }
            "offline" => Some("Android device is offline; reconnect USB or restart adb.".into()),
            other => Some(format!("Android device state: {other}")),
        };
        let name = model.or(device).unwrap_or_else(|| {
            if is_physical {
                format!("Android ({serial})")
            } else {
                format!("Android Emulator ({serial})")
            }
        });
        let (screen_size, os_version) = if available {
            (
                probe_size(serial).unwrap_or((1080, 2400)),
                probe_version(serial),
            )
        } else {
            ((1080, 2400), None)
        };
        phones.push(PhoneInfo {
            id: android_id(serial),
            platform: PhonePlatform::Android,
            name,
            serial: serial.to_string(),
            os_version,
            screen_size,
            available,
            status_note,
            is_physical,
        });
    }
    phones
}

pub(super) fn probe_size(serial: &str) -> Option<(u32, u32)> {
    let bytes = run_adb_checked(serial, &["shell", "wm", "size"], Duration::from_secs(3)).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    // Prefer "Override size: WxH" if present, else "Physical size: WxH".
    let mut found = None;
    for line in text.lines() {
        if let Some((_, rhs)) = line.split_once(':')
            && let Some((w, h)) = rhs.trim().split_once('x')
            && let (Ok(w), Ok(h)) = (w.trim().parse::<u32>(), h.trim().parse::<u32>())
            && w > 0
            && h > 0
        {
            found = Some((w, h));
        }
    }
    found
}

fn probe_version(serial: &str) -> Option<String> {
    let bytes = run_adb_checked(
        serial,
        &["shell", "getprop", "ro.build.version.release"],
        Duration::from_secs(2),
    )
    .ok()?;
    let ver = String::from_utf8_lossy(&bytes).trim().to_string();
    (!ver.is_empty()).then(|| format!("Android {ver}"))
}

/// Capture a PNG screenshot directly from the device (`exec-out screencap -p`).
pub fn capture(serial: &str) -> Result<PhoneShot, String> {
    let png = run_adb_checked(serial, &["exec-out", "screencap", "-p"], CAPTURE_TIMEOUT)?;
    let (width, height) = frame::png_dimensions(&png)
        .ok_or_else(|| "android screencap did not return a valid PNG".to_string())?;
    Ok(PhoneShot { png, width, height })
}

/// Live-preview frame capture for Android: uses `screencap -p` (measured ~236 ms
/// for 555 KB PNG vs ~525 ms for 10.4 MB raw RGBA on 1080x2400 screens), falling
/// back to raw uncompressed `screencap` if PNG encoding fails on older ROMs.
pub fn capture_pixel_buffer(
    serial: &str,
    max_dim: Option<usize>,
) -> Result<
    (
        objc2_core_foundation::CFRetained<objc2_core_video::CVPixelBuffer>,
        u32,
        u32,
    ),
    String,
> {
    if let Ok(shot) = capture(serial)
        && let Ok(decoded) = frame::decode_to_pixel_buffer(&shot.png, max_dim)
    {
        return Ok(decoded);
    }
    let raw = run_adb_checked(serial, &["exec-out", "screencap"], CAPTURE_TIMEOUT)?;
    frame::decode_android_raw_screencap(&raw, max_dim)
}

/// Dump and parse the live Android UI accessibility hierarchy.
pub fn ui_tree(serial: &str) -> Result<PhoneTree, String> {
    let mut idle_state_hit = false;

    // Fast paths: dump straight to /dev/tty (no temp file on device).
    // Try normal dump first, then `--compressed` which reduces tree size and
    // often succeeds on screens with busy layouts or animations.
    for args in [
        &["exec-out", "uiautomator", "dump", "/dev/tty"][..],
        &[
            "exec-out",
            "uiautomator",
            "dump",
            "--compressed",
            "/dev/tty",
        ][..],
    ] {
        match run_adb_checked(serial, args, CMD_TIMEOUT) {
            Ok(bytes) => {
                let text = String::from_utf8_lossy(&bytes);
                if text.contains("<hierarchy") {
                    return parse_android_xml(&text);
                }
                if text.to_ascii_lowercase().contains("idle state") {
                    idle_state_hit = true;
                }
            }
            Err(e) => {
                if e.to_ascii_lowercase().contains("idle state") {
                    idle_state_hit = true;
                }
            }
        }
    }

    // Fallback: dump to /data/local/tmp, read back, and clean up.
    let remote = "/data/local/tmp/agent-screen-ui.xml";
    let dump_res = run_adb_checked(
        serial,
        &["shell", "uiautomator", "dump", "--compressed", remote],
        CMD_TIMEOUT,
    )
    .or_else(|e| {
        if e.to_ascii_lowercase().contains("idle state") {
            idle_state_hit = true;
        }
        run_adb_checked(
            serial,
            &["shell", "uiautomator", "dump", remote],
            CMD_TIMEOUT,
        )
    });
    if let Err(e) = dump_res {
        let _ = run_adb_checked(
            serial,
            &["shell", "rm", "-f", remote],
            Duration::from_secs(2),
        );
        if idle_state_hit || e.to_ascii_lowercase().contains("idle state") {
            return Err(format!(
                "Android uiautomator could not reach idle state (active animation or spinner on screen): {e}. Use computer with screenshot and coordinates instead."
            ));
        }
        return Err(e);
    }
    let bytes = run_adb_checked(serial, &["exec-out", "cat", remote], CMD_TIMEOUT);
    let _ = run_adb_checked(
        serial,
        &["shell", "rm", "-f", remote],
        Duration::from_secs(2),
    );
    let text = String::from_utf8_lossy(&bytes?).into_owned();
    parse_android_xml(&text)
}

/// Execute an action on an Android device.
pub fn perform(info: &PhoneInfo, req: &ActionRequest) -> Result<ActionOutput, String> {
    let serial = &info.serial;
    let mut note = None;
    let mut apps = None;

    // A live scrcpy session (the Viewer, Peek or the card shows the phone)
    // injects in milliseconds; `adb shell input` stays the fallback.
    settle(super::scrcpy::perform(info, req), serial, || {
        perform_adb(info, req, &mut note, &mut apps)
    })?;

    let shot = if req.screenshot {
        if !matches!(req.kind, ActionKind::ListApps) {
            std::thread::sleep(Duration::from_millis(120));
        }
        Some(capture(serial)?)
    } else {
        None
    };
    Ok(ActionOutput { note, apps, shot })
}

/// Finish an action the live session was asked for first. `adb` runs it only
/// when the phone got none of it: after a part got through, running it again
/// would repeat that part (a second scroll, the same text twice).
fn settle(
    outcome: PerformOutcome,
    serial: &str,
    adb: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    match outcome {
        PerformOutcome::Done => Ok(()),
        PerformOutcome::Unavailable => adb(),
        PerformOutcome::FailedBeforeSend(e) => {
            log::warn!("scrcpy input on {serial} failed before it sent anything, using adb: {e}");
            adb()
        }
        PerformOutcome::Invalid(e) => Err(e),
        PerformOutcome::PartialFailure(e) => {
            log::warn!("scrcpy input on {serial} stopped partway, not repeating it over adb: {e}");
            Err(format!(
                "scrcpy input stopped partway through the action ({e}); check the phone screen before retrying"
            ))
        }
    }
}

/// `req` through `adb shell` commands, one process per input event.
fn perform_adb(
    info: &PhoneInfo,
    req: &ActionRequest,
    note: &mut Option<String>,
    apps: &mut Option<Vec<String>>,
) -> Result<(), String> {
    let serial = &info.serial;
    match req.kind {
        ActionKind::Tap => {
            let (x, y) = req.coordinate.ok_or("coordinate is required for tap")?;
            let (xs, ys) = (x.round().to_string(), y.round().to_string());
            run_adb_checked(serial, &["shell", "input", "tap", &xs, &ys], CMD_TIMEOUT)?;
        }
        ActionKind::DoubleTap => {
            let (x, y) = req
                .coordinate
                .ok_or("coordinate is required for double_tap")?;
            let (xs, ys) = (x.round().to_string(), y.round().to_string());
            run_adb_checked(serial, &["shell", "input", "tap", &xs, &ys], CMD_TIMEOUT)?;
            std::thread::sleep(Duration::from_millis(60));
            run_adb_checked(serial, &["shell", "input", "tap", &xs, &ys], CMD_TIMEOUT)?;
        }
        ActionKind::LongPress => {
            let (x, y) = req
                .coordinate
                .ok_or("coordinate is required for long_press")?;
            let dur = req.duration_ms.unwrap_or(700).clamp(300, 5000).to_string();
            let (xs, ys) = (x.round().to_string(), y.round().to_string());
            run_adb_checked(
                serial,
                &["shell", "input", "swipe", &xs, &ys, &xs, &ys, &dur],
                CMD_TIMEOUT,
            )?;
        }
        ActionKind::Swipe => {
            let (x1, y1) = req
                .start_coordinate
                .ok_or("start_coordinate is required for swipe")?;
            let (x2, y2) = req.coordinate.ok_or("coordinate is required for swipe")?;
            let dur = req.duration_ms.unwrap_or(300).clamp(50, 5000).to_string();
            let (x1s, y1s) = (x1.round().to_string(), y1.round().to_string());
            let (x2s, y2s) = (x2.round().to_string(), y2.round().to_string());
            run_adb_checked(
                serial,
                &["shell", "input", "swipe", &x1s, &y1s, &x2s, &y2s, &dur],
                CMD_TIMEOUT,
            )?;
        }
        ActionKind::Scroll => {
            let dir = req
                .scroll_direction
                .ok_or("scroll_direction is required for scroll")?;
            let amount = req.scroll_amount.unwrap_or(5);
            let ((x1, y1), (x2, y2), dur) =
                scroll_to_swipe(req.coordinate, dir, amount, info.screen_size);
            let (x1s, y1s) = (x1.round().to_string(), y1.round().to_string());
            let (x2s, y2s) = (x2.round().to_string(), y2.round().to_string());
            let durs = dur.to_string();
            run_adb_checked(
                serial,
                &["shell", "input", "swipe", &x1s, &y1s, &x2s, &y2s, &durs],
                CMD_TIMEOUT,
            )?;
        }
        ActionKind::Type => {
            let text = req.text.as_deref().ok_or("text is required for type")?;
            *note = type_text(serial, text)?;
        }
        ActionKind::Key => {
            let key_str = req.key.as_deref().ok_or("key is required for key")?;
            let key = PhoneKey::parse(key_str)
                .ok_or_else(|| format!("unsupported phone key: {key_str}"))?;
            let code = key
                .android_keycode()
                .ok_or_else(|| format!("key {key_str} has no Android keycode"))?
                .to_string();
            run_adb_checked(serial, &["shell", "input", "keyevent", &code], CMD_TIMEOUT)?;
        }
        ActionKind::LaunchApp => {
            let app = req.app.as_deref().ok_or("app is required for launch_app")?;
            // `adb shell` hands its joined arguments to the phone's `sh`, so the
            // target is validated and quoted before it gets there.
            match android_launch_target(app)? {
                AndroidLaunch::Component(component) => {
                    let quoted = shell_arg(&component)?;
                    run_adb_checked(
                        serial,
                        &["shell", "am", "start", "-n", &quoted],
                        CMD_TIMEOUT,
                    )?;
                }
                AndroidLaunch::Package(package) => {
                    let quoted = shell_arg(&package)?;
                    run_adb_checked(
                        serial,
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
        }
        ActionKind::OpenUrl => {
            let url = req.url.as_deref().ok_or("url is required for open_url")?;
            let quoted = shell_arg(url)?;
            run_adb_checked(
                serial,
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
        ActionKind::ListApps => {
            let out = run_adb_checked(
                serial,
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

fn type_text(serial: &str, text: &str) -> Result<Option<String>, String> {
    if let Some(chunks) = adb_ascii_chunks(text, ADB_ASCII_CHUNK_LEN) {
        // Send bounded bursts to avoid character drops on long `adb shell input text`
        // calls (midscene #2056).
        for (i, chunk) in chunks.iter().enumerate() {
            if i > 0 {
                std::thread::sleep(Duration::from_millis(30));
            }
            run_adb_checked(serial, &["shell", "input", "text", chunk], CMD_TIMEOUT)?;
        }
        return Ok(None);
    }
    // Non-ASCII (e.g. Chinese), `%`, or multiline: check if ADBKeyboard is ALREADY
    // the active IME before broadcasting (never switch the user's IME, avoiding
    // Open-AutoGLM #429 where an interrupted session leaves the phone without a keyboard).
    if let Ok(ime) = run_adb_checked(
        serial,
        &["shell", "settings", "get", "secure", "default_input_method"],
        Duration::from_secs(2),
    ) && String::from_utf8_lossy(&ime)
        .to_ascii_lowercase()
        .contains("adbkeyboard")
    {
        let encoded = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
        if let Ok(out) = run_adb_checked(
            serial,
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
            let s = String::from_utf8_lossy(&out);
            if s.contains("result=0") || s.contains("Broadcast completed") {
                return Ok(None);
            }
        }
    }
    // Fallback: set clipboard via `cmd clipboard` (Android 13+) and send KEYCODE_PASTE (279).
    // Newlines and tabs stay literal inside single quotes; other control
    // characters (NUL, escape) are refused before they reach the phone's shell.
    let text = text.replace("\r\n", "\n");
    if text
        .chars()
        .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        return Err("text has control characters the phone's shell cannot take".into());
    }
    let cmd = format!("cmd clipboard set '{}'", text.replace('\'', "'\\''"));
    if run_adb_checked(serial, &["shell", &cmd], CMD_TIMEOUT).is_ok() {
        run_adb_checked(serial, &["shell", "input", "keyevent", "279"], CMD_TIMEOUT)?;
        return Ok(Some("Typed text via Android clipboard paste.".to_string()));
    }
    Err("Android `input text` only supports ASCII without '%'; install ADBKeyboard or use Android 13+ clipboard support for Unicode/special text.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `settle`'s result, and whether it ran `adb`.
    fn settled(outcome: PerformOutcome) -> (Result<(), String>, bool) {
        let mut ran = false;
        let result = settle(outcome, "test-serial", || {
            ran = true;
            Ok(())
        });
        (result, ran)
    }

    #[test]
    fn adb_runs_an_action_the_phone_got_none_of() {
        assert_eq!(settled(PerformOutcome::Unavailable), (Ok(()), true));
        assert_eq!(
            settled(PerformOutcome::FailedBeforeSend("session ended".into())),
            (Ok(()), true)
        );
    }

    #[test]
    fn adb_failure_is_the_result_after_a_fallback() {
        let result = settle(
            PerformOutcome::FailedBeforeSend("session ended".into()),
            "test-serial",
            || Err("device offline".into()),
        );
        assert_eq!(result, Err("device offline".to_string()));
    }

    #[test]
    fn a_finished_action_skips_adb() {
        assert_eq!(settled(PerformOutcome::Done), (Ok(()), false));
    }

    #[test]
    fn adb_does_not_repeat_an_action_that_stopped_partway() {
        let (result, ran) = settled(PerformOutcome::PartialFailure("broken pipe".into()));
        assert!(!ran, "adb would repeat the part the phone already got");
        let message = result.expect_err("the caller must hear the action stopped");
        assert_eq!(
            message,
            "scrcpy input stopped partway through the action (broken pipe); check the phone screen before retrying"
        );
    }

    #[test]
    fn an_invalid_request_fails_without_adb() {
        assert_eq!(
            settled(PerformOutcome::Invalid(
                "coordinate is required for tap".into()
            )),
            (Err("coordinate is required for tap".to_string()), false)
        );
    }
}
