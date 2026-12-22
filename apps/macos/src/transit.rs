//! The Transit Display (中转区, ADR 0031): with the experimental setting on,
//! a Handover whose Agent Session stops using its display waits on one
//! hidden display instead of moving onto the user's screen unasked. The
//! rules are in `agent_screen_model::transit`.
//!
//! The setting is kept in the instance's store (`state`, ADR 0035),
//! `{"on": true}`, so the e2e instance never changes the developer's.

use crate::core::Core;
use crate::core::handover::in_flight::owed;
use crate::model::{DEFAULT_SIZE, DisplayId, GivenBack, Home, Origin, WindowTarget};
use agent_screen_model::transit::{AfterSend, InTransit, Source, after_send};
use agent_screen_store::records::Transit as Setting;
use gpui::{AsyncApp, Entity};
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Opening {
    Checking(DisplayId, u64),
    Making,
}

impl Opening {
    /// Take `slot` for this opening. False while another holds it.
    pub(crate) fn reserve(self, slot: &mut Option<Self>) -> bool {
        if slot.is_some() {
            return false;
        }
        *slot = Some(self);
        true
    }

    /// Free `slot`. False when this opening lost it meanwhile.
    pub(crate) fn release(self, slot: &mut Option<Self>) -> bool {
        slot.take_if(|held| *held == self).is_some()
    }
}

enum Next {
    Home,
    Reuse(DisplayId),
    Make,
    Wait,
}

/// The setting, off without one.
pub(crate) fn load() -> bool {
    crate::state::store()
        .get::<Setting>()
        .is_some_and(|setting| setting.on)
}

pub(crate) fn save(on: bool) {
    if !crate::state::store().put(&Setting { on }) {
        tracing::warn!("transit: couldn't save the setting");
    }
}

/// The Transit Display for a return (rule 8): the one there is, else a
/// spare, else a new one the display budget allows. None sends the window
/// home, as when the user turned the setting off meanwhile. Each Some
/// keeps the display until `arrived`.
pub(crate) async fn open(core: &Entity<Core>, cx: &mut AsyncApp) -> Option<DisplayId> {
    // One display: a return while another makes it waits for that one.
    loop {
        let next = core.update(cx, |c, _| {
            if !c.displays.transit.enabled {
                Next::Home
            } else if let Some(Source::Reuse(id)) = c.displays.transit.source(false, false) {
                c.displays.transit.begin_arrival();
                Next::Reuse(id)
            } else if Opening::Making.reserve(&mut c.transit_opening) {
                Next::Make
            } else {
                Next::Wait
            }
        });
        match next {
            Next::Home => return None,
            Next::Reuse(id) => return Some(id),
            Next::Make => break,
            Next::Wait => {
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
            }
        }
    }
    // Other returns wait for this one to end.
    let making = owed((), core.downgrade(), cx, |c, (), _| {
        Opening::Making.release(&mut c.transit_opening);
    });
    let made = making
        .through(crate::core::make_display(core, DEFAULT_SIZE, cx))
        .await;
    core.update(cx, |c, cx| {
        Opening::Making.release(&mut c.transit_opening);
        let id = match made {
            Ok(Some((handle, name))) => c.adopt(handle, name, DEFAULT_SIZE, None, cx),
            Ok(None) => None,
            Err(why) => {
                tracing::info!("transit: no display for it ({why}); the windows go home");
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
            tracing::info!("transit: the setting went off; display {id} closes");
            c.close_transit_if_empty(cx);
            return None;
        }
        tracing::info!("transit: display {id} is the Transit Display");
        crate::lifecycle::note("transit", id, "");
        c.displays.transit.begin_arrival();
        Some(id)
    })
}

/// How a window `send` moved fared.
pub(crate) enum Sent {
    /// It waits on the Transit Display.
    Waits,
    /// It reached the display as the user turned the setting off: it goes
    /// home from there, given back.
    Home(Box<GivenBack>),
    /// It didn't arrive: it goes home from where it was.
    Failed,
}

/// The returns `open` let through have arrived or gone home.
pub(crate) fn arrived(core: &Entity<Core>, cx: &mut AsyncApp) {
    core.update(cx, |c, cx| {
        c.displays.transit.end_arrival();
        c.sweep_ended(cx);
    });
}

/// Move `target`, a Handover its session just gave back, onto the Transit
/// Display `to`, keeping `home`, where it returns later (rule 5). It counts
/// as waiting there only once it arrived with the setting still on, so
/// turning the setting off meanwhile never misses it (rule 10).
pub(crate) async fn send(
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
    let placed = crate::control::agent::place_and_hold(target, to, cx)
        .await
        .and_then(|()| test_fault());
    // A failed move can still have put it there: the claim stays until
    // this check says where it is (#454).
    let on_to = match &placed {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!("transit: window {w} didn't reach display {to}: {error}");
            cx.background_executor()
                .spawn(async move { crate::mac::windows::physically_on_display(to, target) })
                .await
        }
    };
    core.update(cx, |c, cx| {
        cx.notify();
        let still_transit = c.displays.transit.display == Some(to);
        match after_send(on_to, c.displays.transit.enabled, still_transit) {
            AfterSend::HomeFromOrigin => {
                c.displays.forget_on(to, w);
                Sent::Failed
            }
            AfterSend::HomeFromTransit => {
                tracing::info!(
                    "transit: window {w} is on display {to} as the setting went off or the display closed"
                );
                c.displays
                    .give_back(to, target)
                    .map_or(Sent::Failed, |back| Sent::Home(Box::new(back)))
            }
            AfterSend::Wait => {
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
                if placed.is_err() {
                    tracing::info!("transit: window {w} is on display {to} anyway; it waits there");
                } else {
                    tracing::info!("transit: window {w} waits on display {to}");
                }
                Sent::Waits
            }
        }
    })
}

/// Test builds in the e2e instance with
/// `AGENTSCREEN_TEST_TRANSIT_PLACE=fail_after_move` fail the first move onto
/// the Transit Display after the window got there, so a script takes the
/// path of a move that failed partway (#454).
fn test_fault() -> Result<(), String> {
    static FIRED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let armed = cfg!(debug_assertions)
        && std::env::var("AGENTSCREEN_INSTANCE").as_deref() == Ok("e2e")
        && std::env::var("AGENTSCREEN_TEST_TRANSIT_PLACE").as_deref() == Ok("fail_after_move");
    if armed && !FIRED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        return Err("test fault after the move".into());
    }
    Ok(())
}

/// Last Viewer input timestamp on the Transit Display, mirrored for off-thread
/// move-lane `user_window_allowed_now` checks (#414).
static LAST_VIEWER_INPUT: parking_lot::Mutex<Option<std::time::Instant>> =
    parking_lot::Mutex::new(None);

/// Whether the Transit Display has seen user Viewer input within
/// `VIEWER_IN_USE_MS`, readable off-thread inside a move lane (#414).
pub(crate) fn viewer_in_use_now() -> bool {
    LAST_VIEWER_INPUT.lock().is_some_and(|at| {
        at.elapsed().as_millis() < u128::from(agent_screen_model::transit::VIEWER_IN_USE_MS)
    })
}

/// Clear mirrored Viewer input when the Transit Display closes (#414).
pub(crate) fn clear_viewer_input() {
    *LAST_VIEWER_INPUT.lock() = None;
}

/// The user's input on display `id` in the Viewer: a window on the Transit
/// Display is In Use for a while after it (rule 6).
pub(crate) fn viewer_input(core: &mut Core, id: DisplayId) {
    if core.displays.transit.display == Some(id) {
        *LAST_VIEWER_INPUT.lock() = Some(std::time::Instant::now());
        let now = core.elapsed_ms();
        core.displays.transit.viewer_input(now);
    }
}

/// The Transit Display's label in Peek and the menu bar, with its count.
pub(crate) fn label(count: usize) -> String {
    tf!("Transit ({count})", "中转区（{count}）")
}
