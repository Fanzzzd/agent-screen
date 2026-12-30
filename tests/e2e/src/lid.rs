//! Whether the Mac's lid is really closed with only Agent Displays on, for
//! `lidclosed`: what its run shows depends on it, so anything unclear is no
//! closed lid.

use agent_screen_model::model::DisplayRole;
use anyhow::{Result, bail, ensure};
use serde::Deserialize;
use serde_json::Value;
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

/// The ids of the requests an `inputQueue` reply lists.
pub fn request_ids(reply: &Value) -> Vec<u64> {
    reply["requests"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r["requestId"].as_u64())
        .collect()
}

/// The one request an `inputQueue` reply lists beside those `known`.
pub fn new_request(reply: &Value, known: &[u64]) -> Result<Value> {
    let mut new = reply["requests"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| {
            r["requestId"]
                .as_u64()
                .is_none_or(|id| !known.contains(&id))
        });
    match (new.next(), new.next()) {
        (Some(one), None) if one["requestId"].is_u64() => Ok(one.clone()),
        _ => bail!("not one new request beside {known:?}: {reply}"),
    }
}

/// Whether a request waited on `on` and was withdrawn without ever being
/// allowed or sent, from its two `inputQueue` entries: before the
/// withdrawal, and in its answer.
pub fn never_ran(on: &str, asked: &Value, withdrawn: &Value) -> bool {
    (asked["waitingOn"] == on || asked["lastWaitingOn"] == on)
        && asked["timing"]["allowedAt"].is_null()
        && asked["timing"]["startedAt"].is_null()
        && asked["requestId"].is_u64()
        && withdrawn["requestId"] == asked["requestId"]
        && withdrawn["state"] == "stopped"
        && withdrawn["sent"] == false
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_screen_model::autonomy::{Blocker, Mode, ModeWait};
    use agent_screen_model::input_queue::{Drag, Gate, InputQueue, Owner, Plan, RequestId};
    use agent_screen_model::model::{self, Displays, Rect, WindowTarget};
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

    fn entry(input: &InputQueue, owner: &Owner, id: RequestId) -> Value {
        input.status_with_queue(&Displays::<()>::default(), owner, Some(id), false)["requests"][0]
            .clone()
    }

    /// The model's own replies, for a request that found no screen for the
    /// glow and then no call to wait on it.
    #[test]
    fn a_real_reply_names_a_request_that_never_ran() {
        let mut input = InputQueue::new(Gate {
            mode: || Mode::Yolo,
            protected: |_| false,
            mono_ms: || 0,
            wall_ms: || 0,
        });
        input.register(
            1,
            &model::Owner {
                session_key: "e2e".into(),
                client: "Test".into(),
                title: "Lid".into(),
                connection: 1,
            },
        );
        let owner = input.owner(1, 1).unwrap();
        let target = WindowTarget {
            pid: 1,
            window_id: 7,
        };
        let area = Rect::new(0.0, 0.0, 800.0, 600.0);
        let plan = Plan::Drag(Drag {
            target,
            frame: area,
            drop: target,
            drop_frame: area,
            from_pid: 1,
            to_pid: 1,
            area,
            from: (10.0, 10.0),
            to: (20.0, 10.0),
            flags: 0,
            aim: None,
        });
        let id = input
            .submit(owner.clone(), "drag".into(), "Drag".into(), Some(plan))
            .unwrap();
        let mut seat = input.submitter_seat(id);
        input.set_mode_wait(Some(ModeWait::Blocked(Blocker::NoUserScreen)));
        assert!(!input.wait_look(Some(id), true, &mut seat, false, false));

        let reply = input.status_with_queue(&Displays::<()>::default(), &owner, None, false);
        assert_eq!(request_ids(&reply), [id]);
        assert_eq!(new_request(&reply, &[id + 1]).unwrap()["requestId"], id);
        assert!(new_request(&reply, &[id]).is_err(), "an older request");
        let two = json!({ "requests": [{ "requestId": 1 }, { "requestId": 2 }] });
        assert!(new_request(&two, &[]).is_err(), "whose is the click?");
        assert_eq!(reply["grantActive"], false);
        let asked = entry(&input, &owner, id);
        assert!(
            !never_ran("noUserScreen", &asked, &asked),
            "it can still run"
        );
        assert!(input.withdraw(&owner, id).unwrap());
        let withdrawn = entry(&input, &owner, id);
        assert!(
            never_ran("noUserScreen", &asked, &withdrawn),
            "{asked} {withdrawn}"
        );
        assert!(!never_ran("noUserScreen", &Value::Null, &withdrawn));
        assert!(!never_ran("glowUnavailable", &asked, &withdrawn));

        let mut allowed = asked;
        allowed["timing"]["allowedAt"] = json!(1);
        assert!(!never_ran("noUserScreen", &allowed, &withdrawn));
    }
}
