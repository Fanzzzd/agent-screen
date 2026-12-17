//! The app's saved state (ADR 0035): this instance's `Store`, in the state
//! folder, opened on first use. Each module keeps its own record through
//! it (`agent_screen_store::records`).
//!
//! Sealed records (the Autonomy Mode, ADR 0036) go through `sealer()`.
//!
//! Panic hooks never use it: a panic may come while a thread holds the
//! store's lock. The files a panic hook writes stay files.

use agent_screen_store::{FileSealer, Sealer, Store};
use std::sync::OnceLock;

/// This instance's store.
pub(crate) fn store() -> &'static Store {
    static STORE: OnceLock<Store> = OnceLock::new();
    STORE.get_or_init(|| {
        let dir = agent_screen_mcp::endpoint::state_dir();
        let instance = agent_screen_mcp::endpoint::instance();
        Store::open(&dir, instance.as_deref())
    })
}

/// Which sealer keeps this instance's seal key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SealerKind {
    /// `seal.key` in the state folder: debug and unsigned builds.
    File,
    /// The login keychain: a release signed by a team.
    Keychain,
}

impl SealerKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Keychain => "keychain",
        }
    }
}

/// This instance's sealer. Chosen by the build alone, never by an
/// environment variable or the instance's name: a debug build, or one no
/// team signed, keeps its key in a file and never calls Security.framework;
/// a signed release keeps it in the login keychain, and rejects a file
/// key's seals.
pub(crate) fn sealer() -> &'static dyn Sealer {
    static SEALER: OnceLock<Box<dyn Sealer>> = OnceLock::new();
    SEALER.get_or_init(make_sealer).as_ref()
}

pub(crate) fn sealer_kind() -> SealerKind {
    if signing_team().is_some() {
        SealerKind::Keychain
    } else {
        SealerKind::File
    }
}

/// The team that signed this release, which its keychain item must name;
/// None in a debug build, which never asks Security.framework.
fn signing_team() -> Option<&'static str> {
    static TEAM: OnceLock<Option<String>> = OnceLock::new();
    if cfg!(debug_assertions) {
        return None;
    }
    TEAM.get_or_init(crate::mac::keychain::team_id).as_deref()
}

fn make_sealer() -> Box<dyn Sealer> {
    let instance = agent_screen_mcp::endpoint::instance();
    let kind = sealer_kind();
    tracing::info!("state: seal key in the {}", kind.as_str());
    match signing_team() {
        None => Box::new(FileSealer::open(
            &agent_screen_mcp::endpoint::state_dir(),
            instance.as_deref(),
        )),
        Some(team) => {
            let bundle = objc2_foundation::NSBundle::mainBundle()
                .bundleIdentifier()
                .map(|id| id.to_string())
                .unwrap_or_else(|| "app.agentscreen.AgentScreen".into());
            Box::new(crate::mac::keychain::KeychainSealer::new(
                &bundle,
                team,
                instance.as_deref(),
            ))
        }
    }
}

/// `AgentScreen state dump [--instance <name>]`: every record of the
/// instance's and the Mac's databases, with their health, as JSON. Reads
/// only: a database that isn't there stays so.
pub(crate) fn dump_command(instance: Option<String>) -> i32 {
    let instance = instance.or_else(agent_screen_mcp::endpoint::instance);
    let dir = agent_screen_mcp::endpoint::state_dir();
    let dump = Store::open(&dir, instance.as_deref()).dump();
    match serde_json::to_string_pretty(&dump.to_json()) {
        Ok(text) => cli_out!("{text}\n").map_or_else(|c| c, |()| 0),
        Err(error) => {
            cli_err!("{error}\n");
            1
        }
    }
}

/// Validates `--instance <name>` (letters, digits, and dashes).
pub(crate) fn parse_instance(name: &str) -> Result<String, String> {
    if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        Ok(name.to_string())
    } else {
        Err("--instance takes letters, digits and dashes".into())
    }
}

#[cfg(test)]
mod tests {
    use super::parse_instance;

    #[test]
    fn state_dump_validates_instance_names() {
        assert_eq!(parse_instance("default").as_deref(), Ok("default"));
        assert_eq!(parse_instance("Default").as_deref(), Ok("Default"));
        assert_eq!(parse_instance("e2e-1").as_deref(), Ok("e2e-1"));
        assert!(parse_instance("").is_err());
        assert!(parse_instance("a/b").is_err());
    }
}
