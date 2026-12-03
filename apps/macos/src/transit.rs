//! The Transit Display (中转区, ADR 0031): with the experimental setting on,
//! a Handover whose Agent Session stops using its display waits on one
//! hidden display instead of moving onto the user's screen unasked. The
//! rules are in `agent_screen_model::transit`.
//!
//! The setting is kept in `transit-<instance>.json` in the state folder,
//! `{"on": true}`, so the e2e instance never changes the developer's.

use crate::core::Core;
use crate::model::{DEFAULT_SIZE, DisplayId, Home, Origin, WindowTarget};
use agent_screen_model::transit::{InTransit, Source};
use gpui::{AsyncApp, Entity};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::time::Duration;

fn path() -> PathBuf {
    let instance = agent_screen_mcp::endpoint::instance().unwrap_or_else(|| "default".into());
    agent_screen_mcp::endpoint::state_dir().join(format!("transit-{instance}.json"))
}

/// The setting in the file, off without one.
pub fn load() -> bool {
    std::fs::read_to_string(path())
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|v| v.get("on").and_then(Value::as_bool))
        .unwrap_or(false)
}

pub fn save(on: bool) {
    let path = path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Err(error) = std::fs::write(&path, json!({ "on": on }).to_string()) {
        log::warn!("transit: {}: {error}", path.display());
    }
}

/// The Transit Display for a return (rule 8): the one there is, else a
/// spare, else a new one the display budget allows. None sends the window
/// home. Each Some keeps the display until `arrived`.
pub async fn open(core: &Entity<Core>, cx: &mut AsyncApp) -> Option<DisplayId> {
    // One display: a return while another makes it waits for that one.
    loop {
        let (reuse, making) = core.update(cx, |c, _| {
            let reuse = match c.displays.transit.source(false, false) {
                Some(Source::Reuse(id)) => {
                    c.displays.transit.begin_arrival();
                    Some(id)
                }
                _ => None,
            };
            (reuse, c.transit_making)
        });
        if reuse.is_some() {
            return reuse;
        }
        if !making {
            break;
        }
        cx.background_executor()
            .timer(Duration::from_millis(100))
            .await;
    }
    core.update(cx, |c, _| c.transit_making = true);
    let made = crate::core::make_display(core, DEFAULT_SIZE, cx).await;
    core.update(cx, |c, cx| {
        c.transit_making = false;
        let id = match made {
            Ok(Some((handle, name))) => c.adopt(handle, name, DEFAULT_SIZE, None, cx),
            Ok(None) => None,
            Err(why) => {
                log::info!("transit: no display for it ({why}); the windows go home");
                None
            }
        }?;
        log::info!("transit: display {id} is the Transit Display");
        crate::lifecycle::note("transit", id, "");
        c.displays.transit.display = Some(id);
        c.displays.transit.begin_arrival();
        Some(id)
    })
}

/// The returns `open` let through have arrived or gone home.
pub fn arrived(core: &Entity<Core>, cx: &mut AsyncApp) {
    core.update(cx, |c, cx| {
        c.displays.transit.end_arrival();
        c.sweep_ended(cx);
    });
}

/// Move `target`, a Handover its session just gave back, onto the Transit
/// Display `to`, keeping `home`, where it returns later (rule 5). False when
/// it didn't arrive: the caller sends it home instead.
pub async fn send(
    core: &Entity<Core>,
    to: DisplayId,
    target: WindowTarget,
    home: Option<Home>,
    from_label: &str,
    cx: &mut AsyncApp,
) -> bool {
    let w = target.window_id;
    let ready = core.update(cx, |c, cx| {
        if c.displays.transit.display != Some(to) {
            return false;
        }
        let since_ms = c.elapsed_ms();
        c.displays
            .claim_on(to, target, Origin::HandedOver, home.clone());
        c.displays.transit.arrive(
            to,
            InTransit {
                target,
                home,
                from_label: from_label.to_string(),
                since_ms,
            },
        );
        cx.notify();
        true
    });
    if !ready {
        return false;
    }
    match crate::control::agent::place_and_hold(target, to, cx).await {
        Ok(()) => {
            log::info!("transit: window {w} waits on display {to}");
            true
        }
        Err(error) => {
            log::warn!("transit: window {w} didn't reach display {to}: {error}");
            core.update(cx, |c, cx| {
                c.displays.forget_on(to, w);
                c.displays.transit.leave(w);
                cx.notify();
            });
            false
        }
    }
}

/// The user's input on display `id` in the Viewer: a window on the Transit
/// Display is In Use for a while after it (rule 6).
pub fn viewer_input(core: &mut Core, id: DisplayId) {
    if core.displays.transit.display == Some(id) {
        let now = core.elapsed_ms();
        core.displays.transit.viewer_input(now);
    }
}

/// The Transit Display's label in Peek and the menu bar, with its count.
pub fn label(count: usize) -> String {
    tf!("Transit ({count})", "中转区（{count}）")
}
