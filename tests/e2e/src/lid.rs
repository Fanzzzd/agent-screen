//! Whether the Mac's lid is really closed with only Agent Displays on, for
//! `lidclosed`: what its run shows depends on it, so anything unclear is no
//! closed lid.

use agent_screen_model::model::DisplayRole;
use anyhow::{Result, bail, ensure};
use serde::Deserialize;
use std::collections::BTreeSet;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Lid {
    /// Closed on an unlocked Mac, with only these Agent Displays online and
    /// all of them lit.
    Closed(BTreeSet<u32>),
    /// A screen of the user's is on.
    ScreenOn,
}

/// What `probe topology` prints. A list or the lid is null when macOS gave
/// none.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Topology {
    online: Option<Vec<Display>>,
    active: Option<Vec<u32>>,
    lid_closed: Option<bool>,
    locked: bool,
    console: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Display {
    id: u32,
    vendor: u32,
    model: u32,
    asleep: bool,
}

/// The lid and displays now; an error when they can't be told or serve for
/// no run, as on a locked or sleeping Mac.
pub fn lid() -> Result<Lid> {
    read(&crate::probe(&["topology"])?)
}

fn read(line: &str) -> Result<Lid> {
    let now: Topology = serde_json::from_str(line)?;
    ensure!(!now.locked, "the screen is locked");
    ensure!(now.console, "another user's session is in front");
    let (Some(online), Some(active)) = (now.online, now.active) else {
        bail!("macOS didn't list the displays");
    };
    let mut lit: BTreeSet<u32> = active.into_iter().collect();
    let (mut agents, mut users) = (BTreeSet::new(), BTreeSet::new());
    for display in &online {
        let on = lit.remove(&display.id) && !display.asleep;
        match DisplayRole::from_hardware(display.vendor, display.model, false) {
            DisplayRole::Closet => {}
            DisplayRole::Agent => {
                ensure!(on, "Agent Display {} is dark", display.id);
                agents.insert(display.id);
            }
            DisplayRole::User => {
                ensure!(on, "your screen {} is connected but dark", display.id);
                users.insert(display.id);
            }
        }
    }
    ensure!(lit.is_empty(), "{lit:?} are active but not online");
    if !users.is_empty() {
        return Ok(Lid::ScreenOn);
    }
    ensure!(!agents.is_empty(), "no display is online");
    match now.lid_closed {
        Some(true) => Ok(Lid::Closed(agents)),
        Some(false) => bail!("no screen of yours is online, but the lid is open"),
        None => bail!("this Mac doesn't say whether it has a closed lid"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn display(id: u32, vendor: u32) -> Value {
        json!({ "id": id, "vendor": vendor, "model": 1, "asleep": false })
    }

    fn closed() -> Value {
        json!({ "online": [display(110, 0x5353), display(9, 0x4145)], "active": [110, 9],
                "lid_closed": true, "locked": false, "console": true })
    }

    #[test]
    fn only_a_closed_lid_over_lit_agent_displays_is_real() {
        assert_eq!(
            read(&closed().to_string()).unwrap(),
            Lid::Closed([110].into())
        );
        let mut open = closed();
        open["online"] = json!([display(1, 0x610), display(110, 0x5353)]);
        open["active"] = json!([1, 110]);
        for lid in [json!(false), json!(true), Value::Null] {
            open["lid_closed"] = lid;
            assert_eq!(read(&open.to_string()).unwrap(), Lid::ScreenOn);
        }
    }

    #[test]
    fn anything_unclear_is_an_error() {
        let mut dark = display(110, 0x5353);
        dark["asleep"] = json!(true);
        for (key, value) in [
            ("online", Value::Null),
            ("online", json!([])),
            ("online", json!([dark])),
            ("online", json!([{ "id": 110 }])),
            // The user's screen is only in one of the lists.
            (
                "online",
                json!([display(1, 0x610), display(110, 0x5353), display(9, 0x4145)]),
            ),
            ("active", json!([1, 110, 9])),
            ("active", json!([9])),
            ("active", Value::Null),
            ("lid_closed", json!(false)),
            ("lid_closed", Value::Null),
            ("locked", json!(true)),
            ("console", json!(false)),
        ] {
            let mut now = closed();
            now[key] = value;
            assert!(read(&now.to_string()).is_err(), "{now}");
        }
        assert!(read("").is_err());
    }
}
