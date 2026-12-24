//! What an external program printed, with a limit on how long it may run.

use std::io::Read;
use std::process::{Command, Output, Stdio};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// `command`'s output, or an error once it has run for `limit`; it is killed
/// then. Both pipes are drained while it runs, so a long output never stops it.
pub(crate) fn output_within(command: &mut Command, limit: Duration) -> Result<Output, String> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("couldn't start: {e}"))?;
    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());
    let started = Instant::now();
    let status = loop {
        let error = match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < limit => {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
            Ok(None) => format!("timed out after {} s", limit.as_secs()),
            Err(error) => format!("couldn't be waited for: {error}"),
        };
        // It may be gone already, and the outcome is `error` either way.
        child.kill().ok();
        child.wait().ok();
        return Err(error);
    };
    Ok(Output {
        status,
        stdout: stdout.join().unwrap_or_default(),
        stderr: stderr.join().unwrap_or_default(),
    })
}

fn drain(pipe: Option<impl Read + Send + 'static>) -> JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = pipe
            && let Err(error) = pipe.read_to_end(&mut bytes)
        {
            tracing::warn!("reading a program's output: {error}");
        }
        bytes
    })
}
