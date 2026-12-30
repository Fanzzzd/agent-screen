//! Adopts windows that appear shortly after an agent action (ADR 0007).

use super::super::displays::sync_user_made;
use super::follow::settle_exact;
use crate::control::off;
use crate::core::Core;
use crate::mac::catch::Scan;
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

/// A display's latest agent action.
struct Acted {
    /// What it may have opened, as the looks on the main thread and the
    /// readings off it see it.
    scan: Scan,
    /// The readings: they stop when a newer action takes this one's place.
    _reader: gpui::Task<()>,
}

/// Read the on-screen window ids from the action's start until its
/// deadline, when `LateScan::next_reading` says; dropping the task stops
/// the readings. All off the main thread, the clock included: a reading is
/// dated right after the ids are read, where they are read, so a busy main
/// thread neither delays a reading nor dates it late.
fn read_windows(scan: Scan, cx: &AsyncApp) -> gpui::Task<()> {
    let executor = cx.background_executor().clone();
    cx.background_executor().spawn(async move {
        loop {
            let shown = cg::on_screen_ids();
            // Read after the ids, so a window that showed past the
            // deadline isn't taken as seen before it.
            let read = Instant::now();
            let next = {
                let mut scan = scan.lock();
                scan.observe(read, shown);
                scan.next_reading(read)
            };
            let Some(next) = next else { return };
            executor
                .timer(next.saturating_duration_since(Instant::now()))
                .await;
        }
    })
}

/// Whether the latest agent action on display `id` is still the one that
/// started at `acted`.
pub(in crate::control::agent) fn same_action(id: DisplayId, acted: Instant) -> bool {
    BEFORE.with(|b| {
        b.borrow()
            .get(&id)
            .is_some_and(|a| a.scan.lock().current(Some(acted)))
    })
}

/// The apps the user took back, and the windows that are theirs or may be.
pub(in crate::control::agent) fn user_owned(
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
        .on(id)
        .flat_map(crate::mac::catch::Catch::undecided)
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
    let Some(scan) = BEFORE.with(|b| b.borrow().get(&id).map(|a| a.scan.clone())) else {
        return;
    };
    let acted = scan.lock().acted();
    if acted.elapsed() >= Duration::from_secs(10) {
        return;
    }
    let shown = off(cx, cg::on_screen_ids).await;
    // Seen by this look: kept if it came by the action's deadline. A look
    // that comes after it has what the readings saw in time.
    let read = Instant::now();
    if !same_action(id, acted) {
        return;
    }
    let seen = {
        let mut scan = scan.lock();
        scan.observe(read, shown.iter().copied());
        scan.clone()
    };
    // Most actions open nothing.
    let mut new = seen.undecided(shown);
    if new.is_empty() {
        return;
    }
    new.sort_unstable();
    let in_time: Vec<u32> = new.iter().copied().filter(|w| seen.may_adopt(*w)).collect();
    tracing::debug!(
        "late window: display {id} looked {} ms after its action: new on screen {new:?}, seen within {} ms {in_time:?}",
        read.duration_since(acted).as_millis(),
        new_window::ACTION_WINDOW.as_millis()
    );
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
                        // First shown past the 3 s: may be the user's.
                        && seen.may_adopt(w.target.window_id)
                        && w.layer == 0
                        && !agent_areas.iter().any(|a| a.contains(w.bounds.mid()))
                })
                .map(|w| w.target)
                // The user's presses from the action on count, not only
                // those of the last 3 s: the last look comes after them.
                .partition::<Vec<_>, _>(|w| {
                    new_window::adopts(
                        seen.since(w.window_id),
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
    {
        let mut scan = scan.lock();
        scan.decide(left.iter().map(|w| w.window_id));
        scan.start_moving(opened.iter().map(|w| w.window_id));
    }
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
        let since = scan.lock().since(target.window_id);
        if !new_window::adopts(since, look, &presses) {
            scan.lock().stop_moving(target.window_id);
            core.update(cx, |c, _| c.left_alone.push((id, target.window_id)));
            continue;
        }
        // Only this window: if it closed, nothing of its app takes its
        // place, as an older document of the user's. The action is checked
        // again before the claim and each move.
        let window = target.window_id;
        let moved = settle_exact(core, target, id, acted, cx).await;
        scan.lock().stop_moving(window);
        if let Err(e) = moved {
            tracing::info!(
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
    let scan = new_window::LateScan::new(Instant::now(), before);
    let scan = BEFORE.with(|b| match b.borrow().get(&id) {
        Some(last) => scan.following(&last.scan.lock()),
        None => scan,
    });
    let scan = Scan::new(parking_lot::Mutex::new(scan));
    crate::mac::catch::note_scan(id, &scan);
    let _reader = read_windows(scan.clone(), cx);
    BEFORE.with(|b| b.borrow_mut().insert(id, Acted { scan, _reader }));
}

pub(in crate::control::agent) fn forget_action(id: DisplayId) {
    BEFORE.with(|b| b.borrow_mut().remove(&id));
}

pub(in crate::control::agent) fn latest_action(id: DisplayId) -> Option<Instant> {
    BEFORE.with(|b| b.borrow().get(&id).map(|a| a.scan.lock().acted()))
}

pub(in crate::control::agent) fn last_look(
    id: DisplayId,
    acted: Instant,
    looked: Instant,
) -> Option<Instant> {
    BEFORE.with(|b| {
        let b = b.borrow();
        let mut scan = b.get(&id)?.scan.lock();
        scan.current(Some(acted)).then(|| scan.last_look(looked))?
    })
}
