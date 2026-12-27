//! The AeroSpace claim file: one file per Agent Screen process, named by its
//! process id. AeroSpace reads it when it looks for its ignored displays and
//! windows, and a provider with a different transport implements the same
//! `ClaimProvider` hooks.

use agent_screen_model::claims::Claims;
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::mac::claims::gate::{CLOSED, Gate};
use crate::mac::claims::providers::ClaimProvider;

pub(crate) struct AeroSpaceClaims;
pub(crate) static PROVIDER: AeroSpaceClaims = AeroSpaceClaims;
static GATE: Gate = Gate::new();

fn path() -> PathBuf {
    path_of(std::process::id())
}

fn path_of(pid: u32) -> PathBuf {
    dirs::data_dir()
        .unwrap_or_default()
        .join("AeroSpace/claims")
        .join(format!("{pid}.json"))
}

fn disabled() -> bool {
    cfg!(debug_assertions) && std::env::var("AGENTSCREEN_NO_CLAIMS").as_deref() == Ok("1")
}

impl AeroSpaceClaims {
    fn publish_at(claims: &Claims, path: &Path, gate: &Gate, disabled: bool) -> Result<(), String> {
        if disabled || gate.is_closed() {
            return Ok(());
        }
        write_at(claims, path, gate).map_err(|error| format!("{}: {error}", path.display()))
    }
}

impl ClaimProvider for AeroSpaceClaims {
    fn publish(&self, claims: &Claims) -> Result<(), String> {
        Self::publish_at(claims, &path(), &GATE, disabled())
    }

    fn withdraw_all(&self) {
        remove_or_warn(&path());
    }

    fn hand_over(&self, claims: &Claims, holder: u32) -> Vec<String> {
        match Self::publish_at(claims, &path_of(holder), &GATE, disabled()) {
            Ok(()) => vec![holder.to_string()],
            Err(error) => {
                tracing::warn!("claims: could not hand over: {error}");
                Vec::new()
            }
        }
    }

    fn take_back(&self, handed: &[String]) {
        for pid in handed.iter().filter_map(|pid| pid.parse().ok()) {
            remove_or_warn(&path_of(pid));
        }
    }

    fn close(&self, deadline: Instant) {
        close_at(&path(), &GATE, deadline);
    }
}

fn close_at(path: &Path, gate: &Gate, deadline: Instant) {
    if !gate.close(deadline) {
        tracing::warn!("claims: the claim file is still being written at quit");
    }
    remove_or_warn(path);
}

fn remove(path: &Path) -> std::io::Result<()> {
    match fs_err::remove_file(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn remove_or_warn(path: &Path) {
    if let Err(error) = remove(path) {
        tracing::warn!("claims: removing the claim file failed: {error}");
    }
}

fn write_at(claims: &Claims, path: &Path, gate: &Gate) -> std::io::Result<()> {
    if claims.is_empty() {
        return remove(path);
    }
    if let Some(parent) = path.parent() {
        fs_err::create_dir_all(parent)?;
    }
    let temporary = path.with_extension("json.tmp");
    fs_err::write(&temporary, claims.to_json())?;
    let renamed = gate.put(|| fs_err::rename(&temporary, path), || remove_or_warn(path));
    renamed.unwrap_or_else(|| {
        remove_or_warn(&temporary);
        Err(std::io::Error::other(CLOSED))
    })
}

/// Remove the claim files of Agent Screens that died without removing
/// their own, as after a kill or a crash. At start.
pub(crate) fn sweep_dead() {
    let own = path();
    let Some(dir) = own.parent() else {
        return;
    };
    let Ok(entries) = fs_err::read_dir(dir) else {
        return;
    };
    let names: Vec<String> = entries
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    let stale = agent_screen_model::claims::stale_claim_files(&names, std::process::id(), |pid| {
        agent_screen_mcp::process::identity(i64::from(pid)).map(|i| i.executable)
    });
    for name in stale {
        if fs_err::remove_file(dir.join(&name)).is_ok() {
            tracing::info!("claims: removed {name}, left by an Agent Screen that is gone");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_screen_model::claims::Publication;
    use std::time::Duration;

    #[test]
    fn publishes_without_aerospace_running() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("claims.json");
        let mut claims = Claims::new();
        claims.add_display(3);
        AeroSpaceClaims::publish_at(&claims, &path, &Gate::new(), false).unwrap();
        assert_eq!(fs_err::read_to_string(&path).unwrap(), claims.to_json());
        let unused = root.path().join("disabled.json");
        AeroSpaceClaims::publish_at(&claims, &unused, &Gate::new(), true).unwrap();
        assert!(!unused.exists());
    }

    /// The writer passed every earlier check and wrote its temporary file
    /// before the quit began.
    #[test]
    fn a_write_under_way_at_quit_puts_no_claim_file_back() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("claims.json");
        let temporary = path.with_extension("json.tmp");
        let gate = Gate::new();
        let mut claims = Claims::new();
        claims.add_display(3);
        write_at(&claims, &path, &gate).unwrap();
        claims.add_display(4);
        std::thread::scope(|scope| {
            let mut writer = None;
            gate.put(
                || {
                    writer = Some(scope.spawn(|| write_at(&claims, &path, &gate)));
                    while !temporary.exists() {
                        std::thread::yield_now();
                    }
                    // Another rename is under way: the quit gives up on it.
                    close_at(&path, &gate, Instant::now() + Duration::from_millis(20));
                    assert!(!path.exists());
                },
                || {},
            );
            assert!(writer.unwrap().join().unwrap().is_err());
        });
        assert!(!path.exists());
        assert!(!temporary.exists());
        AeroSpaceClaims::publish_at(&claims, &path, &gate, false).unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn failed_display_write_recovers_on_claim_with_the_real_publisher() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("claims.json");
        let gate = Gate::new();
        let mut state = Publication::new();
        // A directory at the temporary-file path makes the canonical write
        // fail without changing any user path or permission.
        fs_err::create_dir(path.with_extension("json.tmp")).unwrap();
        assert!(
            state
                .publish(false, |c| c.add_display(3), |c| write_at(c, &path, &gate))
                .is_err()
        );
        assert!(state.desired().has_display(3));
        assert!(!state.published().has_display(3));
        assert!(!path.exists());
        fs_err::remove_dir(path.with_extension("json.tmp")).unwrap();
        state
            .publish(false, |c| c.claim(7, 3), |c| write_at(c, &path, &gate))
            .unwrap();
        assert_eq!(
            fs_err::read_to_string(&path).unwrap(),
            r#"{"version":1,"displays":[3],"windows":[7]}"#
        );
        assert_eq!(state.desired(), state.published());
        fs_err::create_dir(path.with_extension("json.tmp")).unwrap();
        let published = state.published().to_json();
        assert!(
            state
                .publish(false, |c| c.release(7), |c| write_at(c, &path, &gate))
                .is_err()
        );
        assert_eq!(fs_err::read_to_string(&path).unwrap(), published);
        assert_eq!(state.published().to_json(), published);
        fs_err::remove_dir(path.with_extension("json.tmp")).unwrap();
        state
            .publish(false, |c| c.release(7), |c| write_at(c, &path, &gate))
            .unwrap();
        assert_eq!(
            fs_err::read_to_string(&path).unwrap(),
            state.published().to_json()
        );
    }
}
