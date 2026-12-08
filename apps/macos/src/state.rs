//! The app's saved state (ADR 0035): this instance's `Store`, in the state
//! folder, opened on first use. Each module keeps its own record through
//! it (`agent_screen_store::records`).
//!
//! Panic hooks never use it: a panic may come while a thread holds the
//! store's lock. The files a panic hook writes stay files.

use agent_screen_store::Store;
use std::sync::OnceLock;

/// This instance's store.
pub fn store() -> &'static Store {
    static STORE: OnceLock<Store> = OnceLock::new();
    STORE.get_or_init(|| {
        let dir = agent_screen_mcp::endpoint::state_dir();
        let instance = agent_screen_mcp::endpoint::instance();
        Store::open(&dir, instance.as_deref())
    })
}

/// `AgentScreen state dump [--instance <name>]`: every record of the
/// instance's and the Mac's databases, with their health, as JSON. Reads
/// only: a database that isn't there stays so.
pub fn dump_command(args: &[String]) -> i32 {
    let instance = match dump_instance(args, agent_screen_mcp::endpoint::instance()) {
        Ok(instance) => instance,
        Err(message) => {
            eprintln!("{message}");
            return 2;
        }
    };
    let dir = agent_screen_mcp::endpoint::state_dir();
    let dump = Store::open(&dir, instance.as_deref()).dump();
    match serde_json::to_string_pretty(&dump.to_json()) {
        Ok(text) => {
            println!("{text}");
            0
        }
        Err(error) => {
            eprintln!("{error}");
            1
        }
    }
}

/// The instance `state dump` reads: `--instance <name>` as
/// `AGENTSCREEN_INSTANCE=<name>` names it, so `--instance default` is the
/// instance named `default`, not the user's app; without it, this
/// process's instance (`current`), None for the user's app.
fn dump_instance(args: &[String], current: Option<String>) -> Result<Option<String>, String> {
    let mut instance = current;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--instance" => match args.next() {
                Some(name) if valid_instance(name) => instance = Some(name.clone()),
                _ => return Err("--instance takes letters, digits and dashes".into()),
            },
            other => {
                return Err(format!(
                    "usage: AgentScreen state dump [--instance <name>] (not {other})"
                ));
            }
        }
    }
    Ok(instance)
}

fn valid_instance(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

#[cfg(test)]
mod tests {
    use super::dump_instance;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn state_dump_names_instances_as_the_environment_does() {
        assert_eq!(dump_instance(&args(&[]), None), Ok(None));
        assert_eq!(
            dump_instance(&args(&[]), Some("e2e".into())),
            Ok(Some("e2e".into()))
        );
        assert_eq!(
            dump_instance(&args(&["--instance", "default"]), None),
            Ok(Some("default".into()))
        );
        assert_eq!(
            dump_instance(&args(&["--instance", "Default"]), None),
            Ok(Some("Default".into()))
        );
        assert!(dump_instance(&args(&["--instance"]), None).is_err());
        assert!(dump_instance(&args(&["--instance", "a/b"]), None).is_err());
        assert!(dump_instance(&args(&["--other"]), None).is_err());
    }
}
