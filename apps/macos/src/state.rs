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
    let mut instance = agent_screen_mcp::endpoint::instance();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--instance" => match args.next() {
                Some(name) if valid_instance(name) => {
                    instance = (name != "default").then(|| name.clone());
                }
                _ => {
                    eprintln!("--instance takes letters, digits and dashes");
                    return 2;
                }
            },
            other => {
                eprintln!("usage: AgentScreen state dump [--instance <name>] (not {other})");
                return 2;
            }
        }
    }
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

fn valid_instance(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}
