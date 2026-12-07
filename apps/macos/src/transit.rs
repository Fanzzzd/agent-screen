//! The Transit Display (中转区, ADR 0031): with the experimental setting on,
//! a Handover whose Agent Session stops using its display waits on one
//! hidden display instead of moving onto the user's screen unasked. The
//! rules are in `agent_screen_model::transit`.
//!
//! The setting is kept in `transit-<instance>.json` in the state folder,
//! `{"on": true}`, so the e2e instance never changes the developer's.

use crate::core::Core;
use crate::model::{DEFAULT_SIZE, DisplayId, GivenBack, Home, Origin, WindowTarget};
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
/// home, as when the user turned the setting off meanwhile. Each Some
/// keeps the display until `arrived`.
pub async fn open(core: &Entity<Core>, cx: &mut AsyncApp) -> Option<DisplayId> {
    // One display: a return while another makes it waits for that one.
    loop {
        let (reuse, making) = core.update(cx, |c, _| {
            if !c.displays.transit.enabled {
                return (None, false);
            }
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
            if !core.read_with(cx, |c, _| c.displays.transit.enabled) {
                return None;
            }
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
        let was_none = c.displays.transit.display.is_none();
        c.displays.transit.display = Some(id);
        if was_none {
            clear_viewer_input();
        }
        if !c.displays.transit.enabled {
            // Turned off while macOS made it: nothing waits, and it closes.
            log::info!("transit: the setting went off; display {id} closes");
            c.close_transit_if_empty(cx);
            return None;
        }
        log::info!("transit: display {id} is the Transit Display");
        crate::lifecycle::note("transit", id, "");
        c.displays.transit.begin_arrival();
        Some(id)
    })
}

/// How a window `send` moved fared.
pub enum Sent {
    /// It waits on the Transit Display.
    Waits,
    /// It reached the display as the user turned the setting off: it goes
    /// home from there, given back.
    Home(Box<GivenBack>),
    /// It didn't arrive: it goes home from where it was.
    Failed,
}

/// The returns `open` let through have arrived or gone home.
pub fn arrived(core: &Entity<Core>, cx: &mut AsyncApp) {
    core.update(cx, |c, cx| {
        c.displays.transit.end_arrival();
        c.sweep_ended(cx);
    });
}

/// Move `target`, a Handover its session just gave back, onto the Transit
/// Display `to`, keeping `home`, where it returns later (rule 5). It counts
/// as waiting there only once it arrived with the setting still on, so
/// turning the setting off meanwhile never misses it (rule 10).
pub async fn send(
    core: &Entity<Core>,
    to: DisplayId,
    target: WindowTarget,
    home: Option<Home>,
    from_label: &str,
    cx: &mut AsyncApp,
) -> Sent {
    let w = target.window_id;
    // Claimed first: AeroSpace leaves a claimed window alone (ADR 0006).
    let ready = core.update(cx, |c, cx| {
        let ready = c.displays.transit.enabled && c.displays.transit.display == Some(to);
        if ready {
            c.displays
                .claim_on(to, target, Origin::HandedOver, home.clone());
            cx.notify();
        }
        ready
    });
    if !ready {
        return Sent::Failed;
    }
    if let Err(error) = crate::control::agent::place_and_hold(target, to, cx).await {
        log::warn!("transit: window {w} didn't reach display {to}: {error}");
        core.update(cx, |c, cx| {
            c.displays.forget_on(to, w);
            cx.notify();
        });
        return Sent::Failed;
    }
    core.update(cx, |c, cx| {
        cx.notify();
        if !c.displays.transit.enabled || c.displays.transit.display != Some(to) {
            log::info!(
                "transit: window {w} reached display {to} as the setting went off or the display closed"
            );
            return c
                .displays
                .give_back(to, target)
                .map_or(Sent::Failed, |back| Sent::Home(Box::new(back)));
        }
        let since_ms = c.elapsed_ms();
        c.displays.transit.arrive(
            to,
            InTransit {
                target,
                home,
                from_label: from_label.to_string(),
                since_ms,
            },
        );
        log::info!("transit: window {w} waits on display {to}");
        Sent::Waits
    })
}

/// Last Viewer input timestamp on the Transit Display, mirrored for off-thread
/// move-lane `user_window_allowed_now` checks (#414).
static LAST_VIEWER_INPUT: std::sync::Mutex<Option<std::time::Instant>> =
    std::sync::Mutex::new(None);

/// Whether the Transit Display has seen user Viewer input within
/// `VIEWER_IN_USE_MS`, readable off-thread inside a move lane (#414).
pub fn viewer_in_use_now() -> bool {
    LAST_VIEWER_INPUT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_some_and(|at| {
            at.elapsed().as_millis() < u128::from(agent_screen_model::transit::VIEWER_IN_USE_MS)
        })
}

/// Clear mirrored Viewer input when the Transit Display closes (#414).
pub fn clear_viewer_input() {
    *LAST_VIEWER_INPUT.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// The user's input on display `id` in the Viewer: a window on the Transit
/// Display is In Use for a while after it (rule 6).
pub fn viewer_input(core: &mut Core, id: DisplayId) {
    if core.displays.transit.display == Some(id) {
        *LAST_VIEWER_INPUT.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(std::time::Instant::now());
        let now = core.elapsed_ms();
        core.displays.transit.viewer_input(now);
    }
}

/// The Transit Display's label in Peek and the menu bar, with its count.
pub fn label(count: usize) -> String {
    tf!("Transit ({count})", "中转区（{count}）")
}
