//! Isolated Wayland clipboard read/write helpers for active user Takeover.
//!
//! Operates strictly against one Agent Display's private `WAYLAND_DISPLAY` socket
//! (never touching the host desktop's display or clipboard environment).

use super::DisplayEnv;
use anyhow::{Context, Result};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::process::Command;

const CLIPBOARD_IO_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_CLIPBOARD_BYTES: usize = 1024 * 1024;

/// Read UTF-8 text from an isolated Agent Display's Wayland clipboard.
pub(crate) async fn read_display_text(env: &DisplayEnv) -> Result<Option<String>> {
    for mime in ["text/plain;charset=utf-8", "text/plain"] {
        let mut cmd = Command::new("wl-paste");
        cmd.args(["--no-newline", "--type", mime])
            .env_clear()
            .env("PATH", "/usr/bin:/bin:/usr/local/bin")
            .env("XDG_RUNTIME_DIR", &env.runtime_dir)
            .env("WAYLAND_DISPLAY", &env.wayland_display)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let read_fut = async {
            let mut child = cmd.spawn().context("failed to run wl-paste")?;
            let stdout = child
                .stdout
                .take()
                .context("wl-paste stdout pipe unavailable")?;
            let mut buf = Vec::new();
            let limit = (MAX_CLIPBOARD_BYTES + 1) as u64;
            stdout
                .take(limit)
                .read_to_end(&mut buf)
                .await
                .context("failed to read wl-paste output")?;
            if buf.len() > MAX_CLIPBOARD_BYTES {
                child.kill().await.ok();
                anyhow::bail!("isolated display clipboard exceeds 1 MiB limit");
            }
            let status = child.wait().await.context("failed to wait for wl-paste")?;
            if status.success() {
                let text = String::from_utf8(buf)
                    .context("isolated display clipboard is not valid UTF-8")?;
                return Ok(Some(text));
            }
            Ok(None)
        };
        if let Some(text) = tokio::time::timeout(CLIPBOARD_IO_TIMEOUT, read_fut)
            .await
            .context("timed out reading isolated display clipboard")??
        {
            return Ok(Some(text));
        }
    }
    Ok(None)
}

/// Write UTF-8 text into an isolated Agent Display's Wayland clipboard.
pub(crate) async fn write_display_text(env: &DisplayEnv, text: &str) -> Result<()> {
    if text.len() > MAX_CLIPBOARD_BYTES {
        anyhow::bail!("clipboard text exceeds 1 MiB limit");
    }
    let mut cmd = Command::new("wl-copy");
    cmd.args(["--type", "text/plain;charset=utf-8"])
        .env_clear()
        .env("PATH", "/usr/bin:/bin:/usr/local/bin")
        .env("XDG_RUNTIME_DIR", &env.runtime_dir)
        .env("WAYLAND_DISPLAY", &env.wayland_display)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let payload = text.as_bytes();
    let write_fut = async {
        let mut child = cmd.spawn().context("failed to run wl-copy")?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(payload)
                .await
                .context("failed to write clipboard text to wl-copy")?;
            stdin.shutdown().await.ok();
        }
        let status = child.wait().await.context("failed to wait for wl-copy")?;
        if !status.success() {
            anyhow::bail!("wl-copy exited with {status}");
        }
        Ok(())
    };
    tokio::time::timeout(CLIPBOARD_IO_TIMEOUT, write_fut)
        .await
        .context("timed out writing isolated display clipboard")?
}
