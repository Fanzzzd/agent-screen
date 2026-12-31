//! Reading an Android screen (`screencap`) and its UI tree (`uiautomator`).

use super::adb_exec::run_adb_transport_checked;
use super::{CAPTURE_TIMEOUT, CMD_TIMEOUT, warn_throttle};
use crate::phone::{PhoneShot, frame};
use agent_screen_model::phone::{PhoneInfo, is_adb_transport_error};
use agent_screen_model::phone_tree::{PhoneTree, parse_android_xml};
use std::time::Duration;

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

/// Capture a PNG screenshot directly from the verified device transport
/// (`exec-out screencap -p`).
pub(super) fn capture_at_generation(
    info: &PhoneInfo,
    expected_gen: u64,
) -> Result<PhoneShot, String> {
    let png = adb_checked(
        info,
        expected_gen,
        &["exec-out", "screencap", "-p"],
        CAPTURE_TIMEOUT,
    )?;
    let (width, height) = frame::png_dimensions(&png)
        .ok_or_else(|| "android screencap did not return a valid PNG".to_string())?;
    Ok(PhoneShot { png, width, height })
}

/// Live-preview frame capture for Android: uses `screencap -p` (measured ~236 ms
/// for 555 KB PNG vs ~525 ms for 10.4 MB raw RGBA on 1080x2400 screens), falling
/// back to raw uncompressed `screencap` if PNG encoding fails on older ROMs.
pub(crate) fn capture_pixel_buffer(
    info: &PhoneInfo,
    expected_gen: u64,
    max_dim: Option<usize>,
) -> Result<
    (
        objc2_core_foundation::CFRetained<objc2_core_video::CVPixelBuffer>,
        u32,
        u32,
    ),
    String,
> {
    let serial = &info.serial;
    let fallback_key = format!("screencap-fallback:{serial}");
    let png_err = match capture_at_generation(info, expected_gen) {
        Ok(shot) => match frame::decode_to_pixel_buffer(&shot.png, max_dim) {
            Ok(decoded) => {
                warn_throttle().clear(&fallback_key);
                return Ok(decoded);
            }
            Err(err) => format!("PNG decode failed: {err}"),
        },
        Err(err) => {
            if is_adb_transport_error(&err)
                || crate::phone::hub::route_generation(&info.id) != expected_gen
            {
                return Err(err);
            }
            err
        }
    };
    warn_throttle().warn(
        &fallback_key,
        &format!(
            "android {serial}: screencap -p failed ({png_err}); falling back to raw screencap"
        ),
    );
    let raw = adb_checked(
        info,
        expected_gen,
        &["exec-out", "screencap"],
        CAPTURE_TIMEOUT,
    )
    .map_err(|raw_err| {
        format!("screencap -p failed ({png_err}); raw screencap failed ({raw_err})")
    })?;
    frame::decode_android_raw_screencap(&raw, max_dim).map_err(|raw_err| {
        format!("screencap -p failed ({png_err}); raw screencap decode failed ({raw_err})")
    })
}

/// Dump and parse the live Android UI accessibility hierarchy from the
/// verified device transport.
pub(super) fn ui_tree_at_generation(
    info: &PhoneInfo,
    expected_gen: u64,
) -> Result<PhoneTree, String> {
    let serial = &info.serial;
    let mut idle_state_hit = false;
    let mut last_fast_err: Option<String> = None;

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
        match adb_checked(info, expected_gen, args, CMD_TIMEOUT) {
            Ok(bytes) => {
                let text = String::from_utf8_lossy(&bytes);
                if text.contains("<hierarchy") {
                    return parse_android_xml(&text);
                }
                if text.to_ascii_lowercase().contains("idle state") {
                    idle_state_hit = true;
                }
                let snippet = text.trim();
                last_fast_err = Some(if snippet.is_empty() {
                    "empty output".to_string()
                } else {
                    snippet.chars().take(160).collect()
                });
            }
            Err(e) => {
                if is_adb_transport_error(&e)
                    || crate::phone::hub::route_generation(&info.id) != expected_gen
                {
                    return Err(e);
                }
                if e.to_ascii_lowercase().contains("idle state") {
                    idle_state_hit = true;
                }
                last_fast_err = Some(e);
            }
        }
    }

    // Fallback: dump to /data/local/tmp, read back, and clean up.
    let remote = "/data/local/tmp/agent-screen-ui.xml";
    tracing::warn!(
        "android {serial}: uiautomator /dev/tty dump failed ({}); falling back to {remote}",
        last_fast_err.as_deref().unwrap_or("unknown error")
    );
    let dump_res = match adb_checked(
        info,
        expected_gen,
        &["shell", "uiautomator", "dump", "--compressed", remote],
        CMD_TIMEOUT,
    ) {
        Ok(out) => Ok(out),
        Err(e) => {
            if is_adb_transport_error(&e)
                || crate::phone::hub::route_generation(&info.id) != expected_gen
            {
                Err(e)
            } else {
                if e.to_ascii_lowercase().contains("idle state") {
                    idle_state_hit = true;
                }
                tracing::warn!(
                    "android {serial}: uiautomator --compressed dump to {remote} failed ({e}); retrying uncompressed"
                );
                adb_checked(
                    info,
                    expected_gen,
                    &["shell", "uiautomator", "dump", remote],
                    CMD_TIMEOUT,
                )
            }
        }
    };
    if let Err(e) = dump_res {
        if crate::phone::hub::route_generation(&info.id) == expected_gen
            && let Err(rm_err) = adb_checked(
                info,
                expected_gen,
                &["shell", "rm", "-f", remote],
                Duration::from_secs(2),
            )
        {
            tracing::debug!(
                "android {serial}: cleanup rm -f {remote} after dump failure: {rm_err}"
            );
        }
        if idle_state_hit || e.to_ascii_lowercase().contains("idle state") {
            return Err(format!(
                "Android uiautomator could not reach idle state (active animation or spinner on screen): {e}. Use computer with screenshot and coordinates instead."
            ));
        }
        return Err(e);
    }
    let bytes = adb_checked(
        info,
        expected_gen,
        &["exec-out", "cat", remote],
        CMD_TIMEOUT,
    );
    if crate::phone::hub::route_generation(&info.id) == expected_gen
        && let Err(rm_err) = adb_checked(
            info,
            expected_gen,
            &["shell", "rm", "-f", remote],
            Duration::from_secs(2),
        )
    {
        tracing::warn!("android {serial}: failed to remove temporary UI dump {remote}: {rm_err}");
    }
    let text = String::from_utf8_lossy(&bytes?).into_owned();
    parse_android_xml(&text)
}
