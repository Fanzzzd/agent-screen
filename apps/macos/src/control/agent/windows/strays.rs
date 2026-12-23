//! Unreported windows and the catches that find them.

use super::super::displays::sync_user_made;
use crate::control::off;
use crate::core::Core;
use crate::mac::{app, cg, windows};
use crate::model::{DisplayId, Rect, WindowTarget};
use agent_screen_model::placement::{Holder, NamedApp};
use gpui::{App, AsyncApp, Entity};
use objc2::MainThreadMarker;
use serde_json::{Value, json};

/// Windows of the agent's apps left on the user's screen because both the
/// user and the agent had just acted, or neither, not reported before.
/// `placeable` says whether `place_window` takes it: it does for apps the
/// agent started; others need a handover.
fn undecided_strays(c: &mut Core, id: DisplayId) -> Vec<Value> {
    sync_user_made(c, id);
    let fresh: Vec<u32> = c
        .kept_catches
        .iter()
        .filter(|(display, _)| *display == id)
        .flat_map(|(_, k)| k.undecided())
        .chain(
            c.left_alone
                .iter()
                .filter(|(display, _)| *display == id)
                .map(|(_, w)| *w),
        )
        .filter(|w| !c.told.contains(&(id, *w)))
        .collect();
    c.left_alone.retain(|(display, _)| *display != id);
    // Most screenshots have nothing to report: skip the window list.
    if fresh.is_empty() {
        return Vec::new();
    }
    let Some(d) = c.displays.get(id) else {
        return Vec::new();
    };
    let shown = windows::all();
    let mut out = Vec::new();
    for window in fresh {
        if !c.told.insert((id, window)) {
            continue;
        }
        let Some(w) = shown.iter().find(|w| w.target.window_id == window) else {
            continue;
        };
        if d.returned.contains(&window) || d.user_made.contains(&window) {
            continue;
        }
        // Moved onto an Agent Display meanwhile, by a catch or a handover.
        if c.displays
            .virtual_displays()
            .any(|a| cg::display_bounds(a.id).contains(w.bounds.mid()))
        {
            continue;
        }
        out.push(json!({
            "windowId": window,
            "app": w.app,
            "placeable": d.is_stray(w.target, false),
        }));
    }
    out
}

/// Name in a screenshot's result the windows an action may have opened that
/// stayed on the user's screen.
pub(in crate::control::agent) fn add_strayed(
    core: &Entity<Core>,
    id: DisplayId,
    result: &mut Value,
    cx: &mut AsyncApp,
) {
    let strayed = core.update(cx, |c, _| undecided_strays(c, id));
    if !strayed.is_empty() {
        result["strayed"] = json!(strayed);
    }
}

/// Whether a kept catch on the display left this window alone as nobody's
/// for sure.
pub(in crate::control::agent) fn undecided(c: &Core, id: DisplayId, window: u32) -> bool {
    c.kept_catches
        .iter()
        .any(|(display, k)| *display == id && k.undecided().contains(&window))
}

/// Whether a window that opened late is still the agent's to move: the
/// user hasn't taken its app back or made it themselves, and the catch
/// didn't leave it alone.
pub(in crate::control::agent) fn still_agents(
    core: &Entity<Core>,
    id: DisplayId,
    target: WindowTarget,
    cx: &mut AsyncApp,
) -> bool {
    core.update(cx, |c, _| {
        sync_user_made(c, id);
        !undecided(c, id, target.window_id)
            && c.displays
                .get(id)
                .is_some_and(|d| d.is_stray(target, false))
    })
}

/// Catch on display `to` the later windows of apps `pids`, which an ended
/// display of the session started and handed to `to` (ADR 0016).
pub(crate) fn catch_again(core: Entity<Core>, to: DisplayId, pids: Vec<i32>, cx: &mut App) {
    let screen = MainThreadMarker::new().and_then(|mtm| app::screen_name(to, mtm));
    cx.spawn(async move |cx: &mut AsyncApp| {
        for pid in pids {
            let catch = crate::mac::catch::Catch::start(pid, to, screen.clone(), None).await;
            keep_catch(&core, to, catch, cx);
        }
    })
    .detach();
}

/// The window `target` landed on display `to`: when another display of the
/// session started its app and has no window of it left, `to` started it
/// from now on, with its catch and the rest of its cold start (#702).
/// Otherwise the app's next pop-up on `to` would go to the display it left.
pub(in crate::control::agent) async fn app_followed(
    core: &Entity<Core>,
    to: DisplayId,
    target: WindowTarget,
    cx: &mut AsyncApp,
) {
    let found = core.read_with(cx, |c, _| {
        let on = c.displays.app_to_hand_on(to, target)?;
        let d = c.displays.get(on.from)?;
        let not_its: std::collections::HashSet<u32> =
            d.returned.iter().chain(&d.given).copied().collect();
        Some((on, not_its))
    });
    let Some((on, not_its)) = found else { return };
    let (from, recorded, pid) = (on.from, on.recorded.clone(), target.pid);
    let holds_some = off(cx, move || {
        let shown = windows::on_display(from);
        let ids = shown.iter().map(|w| w.target.window_id).collect();
        let away = windows::held_off_screen(from, &recorded, &ids, &not_its);
        shown
            .iter()
            .chain(away.iter().map(|(w, _)| w))
            .any(|w| w.target.pid == pid && w.target != target)
    })
    .await;
    if holds_some {
        return;
    }
    core.update(cx, |c, cx| {
        // What the user made in the app goes with it.
        sync_user_made(c, from);
        if !c.displays.hand_on_app(&on) {
            return;
        }
        crate::mac::catch::hand_on_cold_start(from, to, pid);
        match c.kept_catches.iter_mut().find(|(_, k)| k.pid() == pid) {
            Some((display, catch)) => {
                *display = to;
                let screen = MainThreadMarker::new().and_then(|mtm| app::screen_name(to, mtm));
                catch.aim_at(to, screen);
            }
            None => catch_again(cx.entity(), to, vec![pid], cx),
        }
        tracing::info!("app {pid}: its last window left display {from}; display {to} has it now");
        cx.notify();
    });
}

/// Keep the catch on an app this display's session started, for as long
/// as the display lives. A running app's catch ends here: its later windows
/// may be the user's.
pub(in crate::control::agent) fn keep_catch(
    core: &Entity<Core>,
    id: DisplayId,
    catch: Option<crate::mac::catch::Catch>,
    cx: &mut AsyncApp,
) {
    let Some(catch) = catch else { return };
    catch.keep();
    core.update(cx, |c, _| {
        let ours = c
            .displays
            .get(id)
            .is_some_and(|d| d.started.contains(&catch.pid()));
        let kept = c.kept_catches.iter().any(|(_, k)| k.pid() == catch.pid());
        if ours && !kept {
            c.kept_catches.push((id, catch));
        }
    });
}

/// Windows of the apps `launch_app` started for this display that sit on no
/// Agent Display and no display's records, such as one that opened on the
/// user's screen before its catch was ready.
pub(in crate::control::agent) async fn strays(
    core: &Entity<Core>,
    id: DisplayId,
    cx: &mut AsyncApp,
) -> Vec<windows::Window> {
    let (displays, spares) = core.read_with(cx, |c, _| {
        (
            c.displays
                .virtual_displays()
                .map(|d| d.id)
                .collect::<Vec<_>>(),
            c.spare_ids(),
        )
    });
    // AeroSpace may answer late: off the main thread.
    let off_displays: Vec<(windows::Window, bool, crate::model::DisplayRole)> =
        off(cx, move || {
            let placed = windows::kept_on(&displays);
            windows::all()
                .into_iter()
                .filter(|w| w.layer == 0)
                .map(|w| {
                    let held = placed.contains(&w.target.window_id);
                    let role = if windows::on_any(&w.bounds, &spares) {
                        crate::model::DisplayRole::User
                    } else {
                        windows::display_role(&w)
                    };
                    (w, held, role)
                })
                .collect()
        })
        .await;
    core.update(cx, |c, _| {
        let own = c
            .displays
            .get(id)
            .and_then(|d| d.session())
            .map(|key| c.displays.of_session(key))
            .unwrap_or_else(|| vec![id]);
        for &display in &own {
            sync_user_made(c, display);
        }
        // The session's own records count as its strays once off its
        // displays; another session's records don't (ADR 0016).
        let recorded: std::collections::HashSet<u32> = c
            .displays
            .list
            .iter()
            .filter(|d| {
                d.id != id
                    && !own.contains(&d.id)
                    && cg::window_display_role(d.id) == crate::model::DisplayRole::Agent
            })
            .flat_map(|d| d.records.keys().copied())
            .collect();
        if c.displays.get(id).is_none() {
            return Vec::new();
        }
        off_displays
            .into_iter()
            .filter(|(w, held, role)| {
                c.displays.is_session_stray(
                    id,
                    w.target,
                    recorded.contains(&w.target.window_id),
                    *role,
                    *held,
                )
            })
            .map(|(w, _, _)| w)
            .collect()
    })
}

/// Apps' names and bundle ids, looked up once per pid.
#[derive(Default)]
pub(in crate::control::agent) struct AppIds(
    std::collections::HashMap<i32, (Option<String>, Option<String>)>,
);

impl AppIds {
    pub(in crate::control::agent) fn of(&mut self, pid: i32) -> &(Option<String>, Option<String>) {
        self.0
            .entry(pid)
            .or_insert_with(|| (app::name(pid), app::bundle_id(pid)))
    }
}

/// Whether `w` is the window an agent named for `place_window`: by id, or
/// by its app's owner name, name or bundle id (#133).
pub(in crate::control::agent) fn is_named(
    w: &windows::Window,
    wanted: Option<i64>,
    named: Option<&NamedApp>,
    ids: &mut AppIds,
) -> bool {
    match (wanted, named) {
        (Some(wanted), _) => i64::from(w.target.window_id) == wanted,
        (None, Some(named)) => {
            named.is_owner(&w.app) || {
                let (name, bundle_id) = ids.of(w.target.pid);
                named.is_app(&w.app, name.as_deref(), bundle_id.as_deref())
            }
        }
        (None, None) => false,
    }
}

/// Who has each of this app's Agent Displays, and its Display Label, as the
/// session using display `asking` sees them, read on the main thread for a
/// `not_found` worked out off it.
pub(in crate::control::agent) struct Holders(
    std::collections::HashMap<DisplayId, (Holder, String)>,
);

impl Holders {
    pub(in crate::control::agent) fn of(core: &Core, asking: DisplayId) -> Self {
        let session = core.displays.get(asking).and_then(|d| d.session());
        Self(
            core.displays
                .list
                .iter()
                .map(|d| (d.id, (d.holder(session), d.label())))
                .collect(),
        )
    }

    /// Who has the Agent Display owning `window_id` at `bounds` under the
    /// centralized ownership rule (`effective_agent_display`, ADR 0018), and
    /// its label when known or derivable from a cross-instance `0x5353` serial
    /// (#189, L10). Blocking.
    pub(in crate::control::agent) fn at_named(
        &self,
        window_id: u32,
        bounds: &Rect,
    ) -> (Holder, Option<String>) {
        let online = windows::online_display_areas();
        let recorded = windows::recorded_owner(window_id);
        let Some((id, _)) =
            agent_screen_model::arrangement::effective_agent_display(bounds, &online, recorded)
        else {
            return (Holder::Other, None);
        };
        if let Some((h, label)) = self.0.get(&id) {
            return (*h, Some(label.clone()));
        }
        if cg::is_agent_screen(id) {
            let serial = cg::serial(id);
            let label = if serial > 0 {
                format!("display {id} [serial {serial}, another Agent Screen instance]")
            } else {
                format!("display {id} [another Agent Screen instance]")
            };
            return (Holder::Other, Some(label));
        }
        (Holder::Other, None)
    }
}

/// The windows of the display's apps that are the user's: made by them,
/// taken back, or left with them undecided.
pub(in crate::control::agent) fn users_windows(
    c: &mut Core,
    id: DisplayId,
) -> std::collections::HashSet<u32> {
    sync_user_made(c, id);
    let undecided = c
        .kept_catches
        .iter()
        .filter(|(display, _)| *display == id)
        .flat_map(|(_, k)| k.undecided());
    let left = c
        .left_alone
        .iter()
        .filter(|(display, _)| *display == id)
        .map(|(_, w)| *w);
    let mut theirs: std::collections::HashSet<u32> = undecided.chain(left).collect();
    if let Some(d) = c.displays.get(id) {
        theirs.extend(d.user_made.iter().chain(&d.returned).copied());
    }
    theirs
}
