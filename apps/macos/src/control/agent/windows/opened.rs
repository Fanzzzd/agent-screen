//! Adopts windows that appear shortly after an agent action (ADR 0007).

use super::super::displays::sync_user_made;
use super::follow::settle_exact;
use crate::control::off;
use crate::core::Core;
use crate::mac::{cg, windows};
use crate::model::{DisplayId, Rect};
use agent_screen_model::new_window;
use gpui::{AsyncApp, Entity};
use std::time::{Duration, Instant};

thread_local! {
    /// Each display's latest agent action, while the display is in use
    /// (`forget_display`).
    static BEFORE: std::cell::RefCell<std::collections::HashMap<DisplayId, Acted>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

/// What an action's readings off the main thread have seen, shared with
/// the looks on it.
type Readings = std::sync::Arc<std::sync::Mutex<new_window::LateScan>>;

/// A display's latest agent action and what it may have opened.
struct Acted {
    /// Window ids before the action.
    before: std::collections::HashSet<u32>,
    /// What the looks on the main thread saw by the action's deadline,
    /// and the readings each look took in.
    scan: new_window::LateScan,
    /// What the readings off the main thread have seen by the deadline.
    readings: Readings,
    /// The readings themselves: they stop when a newer action takes this
    /// one's place.
    _reader: gpui::Task<()>,
}

/// Read the on-screen window ids from the action that started at `acted`
/// until its deadline, when `LateScan::next_reading` says. The first of
/// the pair holds what was seen by then, as it comes; dropping the second
/// stops the readings. All off the main thread, the clock included: a
/// reading is dated right after the ids are read, where they are read, so
/// a busy main thread neither delays a reading nor dates it late.
fn read_windows(acted: Instant, cx: &AsyncApp) -> (Readings, gpui::Task<()>) {
    let readings = Readings::new(std::sync::Mutex::new(new_window::LateScan::new(acted)));
    let seen = readings.clone();
    let executor = cx.background_executor().clone();
    let reader = cx.background_executor().spawn(async move {
        loop {
            let shown = cg::on_screen_ids();
            // Read after the ids, so a window that showed past the
            // deadline isn't taken as seen before it.
            let read = Instant::now();
            let next = {
                let mut scan = seen
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                scan.observe(read, shown);
                scan.next_reading(read)
            };
            let Some(next) = next else { return };
            executor
                .timer(next.saturating_duration_since(Instant::now()))
                .await;
        }
    });
    (readings, reader)
}

/// Whether the latest agent action on display `id` is still the one that
/// started at `acted`.
pub(in crate::control::agent) fn same_action(id: DisplayId, acted: Instant) -> bool {
    BEFORE.with(|b| {
        b.borrow()
            .get(&id)
            .is_some_and(|a| a.scan.current(Some(acted)))
    })
}

/// The apps the user took back and the windows they may have opened or
/// took back: not the agent's to adopt.
fn user_owned(
    c: &mut Core,
    id: DisplayId,
) -> (
    std::collections::BTreeSet<i32>,
    std::collections::HashSet<u32>,
) {
    sync_user_made(c, id);
    let Some(d) = c.displays.get(id) else {
        return (
            std::collections::BTreeSet::default(),
            std::collections::HashSet::default(),
        );
    };
    let undecided: std::collections::HashSet<u32> = c
        .kept_catches
        .iter()
        .filter(|(display, _)| *display == id)
        .flat_map(|(_, k)| k.undecided())
        .collect();
    (
        d.released.clone(),
        d.user_made
            .iter()
            .chain(&d.returned)
            .copied()
            .chain(undecided)
            .collect::<std::collections::HashSet<u32>>(),
    )
}

fn log_late_window(
    id: DisplayId,
    shown: &std::collections::HashSet<u32>,
    before: &std::collections::HashSet<u32>,
    scan: &new_window::LateScan,
    (read, acted): (Instant, Instant),
) {
    if !log::log_enabled!(log::Level::Debug) {
        return;
    }
    let mut new: Vec<u32> = shown.difference(before).copied().collect();
    new.sort_unstable();
    let in_time: Vec<u32> = new.iter().copied().filter(|w| scan.may_adopt(*w)).collect();
    log::debug!(
        "late window: display {id} looked {} ms after its action: new on screen {new:?}, seen within {} ms {in_time:?}",
        read.duration_since(acted).as_millis(),
        new_window::ACTION_WINDOW.as_millis()
    );
}

/// Windows the latest action opened in an app that has windows on the
/// display, such as `TextEdit`'s new document after New Document, open where
/// the app chooses: the user's screen. Bring them to the display. Windows on
/// any Agent Display, the user's apps and older windows stay where they are.
pub(in crate::control::agent) async fn adopt_opened(
    core: &Entity<Core>,
    id: DisplayId,
    cx: &mut AsyncApp,
) {
    // When this look began: the presses are weighed against it and the
    // action's start, instants of one clock (#342).
    let look = Instant::now();
    let Some((before, acted)) = BEFORE.with(|b| {
        b.borrow()
            .get(&id)
            .filter(|a| a.scan.acted().elapsed() < Duration::from_secs(10))
            .map(|a| (a.before.clone(), a.scan.acted()))
    }) else {
        return;
    };
    // Most actions open nothing; the id list is cheap to compare.
    let shown = off(cx, cg::on_screen_ids).await;
    if shown.is_subset(&before) {
        return;
    }
    // Seen by this look: kept if it came by the action's deadline. A look
    // that comes after it takes what the readings saw in time.
    let read = Instant::now();
    let Some(scan) = BEFORE.with(|b| {
        let mut b = b.borrow_mut();
        let a = b.get_mut(&id).filter(|a| a.scan.acted() == acted)?;
        a.scan.observe(read, shown.iter().copied());
        a.scan.absorb(
            &a.readings
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        Some(a.scan.clone())
    }) else {
        return;
    };
    log_late_window(id, &shown, &before, &scan, (read, acted));
    let agent_areas: Vec<Rect> = core.read_with(cx, |c, _| {
        c.displays
            .virtual_displays()
            .filter(|d| !d.is_ended())
            .map(|d| cg::display_bounds(d.id))
            .collect()
    });
    // The catches' rule: a window the user may have opened stays with
    // them, as does any window of an app they took back.
    let (released, kept_out) = core.update(cx, |c, _| user_owned(c, id));
    let opened = cx
        .background_executor()
        .spawn(async move {
            let pids: std::collections::HashSet<i32> = windows::on_display(id)
                .iter()
                .map(|w| w.target.pid)
                .collect();
            windows::all()
                .into_iter()
                .filter(|w| {
                    pids.contains(&w.target.pid)
                        && !released.contains(&w.target.pid)
                        && !kept_out.contains(&w.target.window_id)
                        && !before.contains(&w.target.window_id)
                        // First shown past the 3 s: may be the user's.
                        && scan.may_adopt(w.target.window_id)
                        && w.layer == 0
                        && !agent_areas.iter().any(|a| a.contains(w.bounds.mid()))
                })
                .map(|w| w.target)
                // The user's presses from the action on count, not only
                // those of the last 3 s: the last look comes after them.
                .partition::<Vec<_>, _>(|w| {
                    new_window::adopts(
                        acted,
                        look,
                        &crate::mac::catch::opener_presses(w.pid),
                    )
                })
        })
        .await;
    let (opened, left) = opened;
    // The user just acted on the app too: leave the window, and tell the
    // agent on its next screenshot.
    if !left.is_empty() {
        core.update(cx, |c, _| {
            c.left_alone.extend(left.iter().map(|w| (id, w.window_id)));
        });
    }
    // Decided for this action: its later looks pass them by. A newer
    // action that began during the lookup has its own windows from before
    // it, and its own looks decide what showed since.
    BEFORE.with(|b| {
        if let Some(a) = b.borrow_mut().get_mut(&id)
            && a.scan.current(Some(acted))
        {
            a.before
                .extend(left.iter().chain(&opened).map(|w| w.window_id));
        }
    });
    for target in opened {
        // A later action started while this one's windows moved: its own
        // looks decide the rest.
        if !same_action(id, acted) {
            return;
        }
        // The user may have pressed something during the lookup or the
        // windows moved before this one.
        let presses = off(cx, move || crate::mac::catch::opener_presses(target.pid)).await;
        // The agent may have acted again during the lookup.
        if !same_action(id, acted) {
            return;
        }
        if !new_window::adopts(acted, look, &presses) {
            core.update(cx, |c, _| c.left_alone.push((id, target.window_id)));
            continue;
        }
        // Only this window: if it closed, nothing of its app takes its
        // place, as an older document of the user's. The action is checked
        // again before the claim and each move.
        if let Err(e) = settle_exact(core, target, id, acted, cx).await {
            log::info!(
                "could not bring an opened window to display {id}: {}",
                e.message
            );
        }
    }
}

pub(in crate::control::agent) fn watch_opened(
    id: DisplayId,
    before: std::collections::HashSet<u32>,
    cx: &AsyncApp,
) {
    // The action starts here, and so do the readings of what it opens:
    // the settle after it may wait out its whole 3 s (`LateScan`).
    let acted = Instant::now();
    let (readings, reader) = read_windows(acted, cx);
    BEFORE.with(|b| {
        b.borrow_mut().insert(
            id,
            Acted {
                before,
                scan: new_window::LateScan::new(acted),
                readings,
                _reader: reader,
            },
        )
    });
}

pub(in crate::control::agent) fn forget_action(id: DisplayId) {
    BEFORE.with(|b| b.borrow_mut().remove(&id));
}

pub(in crate::control::agent) fn latest_action(id: DisplayId) -> Option<Instant> {
    BEFORE.with(|b| b.borrow().get(&id).map(|a| a.scan.acted()))
}

pub(in crate::control::agent) fn last_look(
    id: DisplayId,
    acted: Instant,
    looked: Instant,
) -> Option<Instant> {
    BEFORE.with(|b| {
        let mut b = b.borrow_mut();
        let action = b.get_mut(&id).filter(|a| a.scan.acted() == acted)?;
        action.scan.last_look(looked)
    })
}
