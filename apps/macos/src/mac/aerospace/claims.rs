//! The AeroSpace claim file: one file per Agent Screen process, named by its
//! process id. AeroSpace reads it when it looks for its ignored displays and
//! windows, and a provider with a different transport implements the same
//! `ClaimProvider` hooks.

use agent_screen_model::claims::Claims;
use std::path::PathBuf;

use crate::mac::claims::providers::ClaimProvider;

pub(crate) struct AeroSpaceClaims;
pub(crate) static PROVIDER: AeroSpaceClaims = AeroSpaceClaims;

fn path() -> PathBuf {
    dirs::data_dir()
        .unwrap_or_default()
        .join("AeroSpace/claims")
        .join(format!("{}.json", std::process::id()))
}

fn disabled() -> bool {
    cfg!(debug_assertions) && std::env::var("AGENTSCREEN_NO_CLAIMS").as_deref() == Ok("1")
}

impl AeroSpaceClaims {
    fn publish_at(claims: &Claims, path: &std::path::Path, disabled: bool) -> Result<(), String> {
        if disabled {
            return Ok(());
        }
        write_at(claims, path).map_err(|error| format!("{}: {error}", path.display()))
    }
}

impl ClaimProvider for AeroSpaceClaims {
    fn publish(&self, claims: &Claims) -> Result<(), String> {
        Self::publish_at(claims, &path(), disabled())
    }

    fn withdraw_all(&self) {
        let path = path();
        if let Err(error) = fs_err::remove_file(&path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!("claims: removing the claim file failed: {error}");
        }
    }
}

fn write_at(claims: &Claims, path: &std::path::Path) -> std::io::Result<()> {
    if claims.is_empty() {
        return match fs_err::remove_file(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            result => result,
        };
    }
    if let Some(parent) = path.parent() {
        fs_err::create_dir_all(parent)?;
    }
    let temporary = path.with_extension("json.tmp");
    fs_err::write(&temporary, claims.to_json())?;
    fs_err::rename(&temporary, path)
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

    #[test]
    fn publishes_without_aerospace_running() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("claims.json");
        let mut claims = Claims::new();
        claims.add_display(3);
        AeroSpaceClaims::publish_at(&claims, &path, false).unwrap();
        assert_eq!(fs_err::read_to_string(&path).unwrap(), claims.to_json());
        AeroSpaceClaims::publish_at(&claims, &path, true).unwrap();
        assert_eq!(fs_err::read_to_string(&path).unwrap(), claims.to_json());
    }

    #[test]
    fn failed_display_write_recovers_on_claim_with_the_real_publisher() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("claims.json");
        let mut state = Publication::new();
        // A directory at the temporary-file path makes the canonical write
        // fail without changing any user path or permission.
        fs_err::create_dir(path.with_extension("json.tmp")).unwrap();
        assert!(
            state
                .publish(false, |c| c.add_display(3), |c| write_at(c, &path))
                .is_err()
        );
        assert!(state.desired().has_display(3));
        assert!(!state.published().has_display(3));
        assert!(!path.exists());
        fs_err::remove_dir(path.with_extension("json.tmp")).unwrap();
        state
            .publish(false, |c| c.claim(7, 3), |c| write_at(c, &path))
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
                .publish(false, |c| c.release(7), |c| write_at(c, &path))
                .is_err()
        );
        assert_eq!(fs_err::read_to_string(&path).unwrap(), published);
        assert_eq!(state.published().to_json(), published);
        fs_err::remove_dir(path.with_extension("json.tmp")).unwrap();
        state
            .publish(false, |c| c.release(7), |c| write_at(c, &path))
            .unwrap();
        assert_eq!(
            fs_err::read_to_string(&path).unwrap(),
            state.published().to_json()
        );
    }
}
