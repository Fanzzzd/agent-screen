use anyhow::{Result, bail};
use std::path::Path;

/// Test displays made in the last hour, across every script and agent on
/// this Mac, when E2E_DISPLAYS_PER_HOUR sets a limit; none by default.
/// Each new display makes WindowServer and ColorSync reconfigure, and about
/// 60 in 11 minutes froze the Mac on 2026-10-20.
fn displays_per_hour() -> usize {
    std::env::var("E2E_DISPLAYS_PER_HOUR")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(usize::MAX)
}

/// Count one display against the hourly budget, or fail once it is spent.
/// A reused spare counts too: a script can't tell beforehand.
pub fn spend_display() -> Result<()> {
    let ledger = Path::new("/tmp/agent-screen-test-displays");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let mut times: Vec<u64> = std::fs::read_to_string(ledger)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.trim().parse().ok())
        .filter(|&t: &u64| now.saturating_sub(t) < 3600)
        .collect();
    if times.len() >= displays_per_hour() {
        let wait = 3600 - now.saturating_sub(times[0]);
        bail!(
            "test scripts made {} displays in the last hour, the most this Mac takes safely; try again in {} min",
            times.len(),
            wait / 60 + 1
        );
    }
    times.push(now);
    use std::fmt::Write as _;
    let mut text = String::new();
    for t in &times {
        let _ = writeln!(text, "{t}");
    }
    std::fs::write(ledger, text)?;
    Ok(())
}
