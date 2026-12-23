//! Unreported windows and the catches that find them.

use super::super::displays::sync_user_made;
use crate::control::off;
use crate::core::Core;
use crate::mac::catch::{Authority, Catch, Hold};
use crate::mac::{app, cg, claims, windows};
use crate::model::{DisplayId, Rect, WindowTarget};
use agent_screen_model::model::{AppHandOn, At, Found, HandOn};
use agent_screen_model::new_window::made::Made;
use agent_screen_model::placement::{Holder, NamedApp};
use gpui::{AsyncApp, Context, Entity};
use objc2::MainThreadMarker;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::time::{Duration, Instant};

/// Windows of the agent's apps left on the user's screen because both the
/// user and the agent had just acted, or neither, not reported before.
/// `placeable` says whether `place_window` takes it: it does for apps the
/// agent started; others need a handover.
fn undecided_strays(c: &mut Core, id: DisplayId) -> Vec<Value> {
    sync_user_made(c, id);
    let fresh: Vec<u32> = c
        .kept_catches
        .on(id)
        .flat_map(Catch::undecided)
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
        .on(id)
        .any(|k| k.undecided().contains(&window))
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

fn screen_of(display: DisplayId) -> Option<String> {
    MainThreadMarker::new().and_then(|mtm| app::screen_name(display, mtm))
}

/// Catch on display `to` the later windows of apps `pids`, which another
/// display of the session started and handed to `to` (ADR 0016, #702).
/// From here on `to` answers for each app: one that leaves it, or `to`'s
/// end, stops a catch that still registers too.
pub(crate) fn catch_again(c: &mut Core, to: DisplayId, pids: Vec<i32>, cx: &mut Context<Core>) {
    for pid in pids {
        let (token, authority) = expect_catch(c, to, pid);
        cx.spawn(async move |core, cx| {
            let catch = Catch::start_kept(pid, authority).await;
            core.update(cx, |c, _| install_catch(c, token, pid, catch))
                .ok();
        })
        .detach();
    }
}

fn expect_catch(c: &mut Core, to: DisplayId, pid: i32) -> (u64, std::sync::Arc<Authority>) {
    let authority = Authority::new(to, screen_of(to), false);
    let token = c.kept_catches.expect(to, pid, Hold::new(&authority));
    (token, authority)
}

/// The catch registered, or couldn't. One whose app or display went
/// meanwhile has no say any more, and goes here.
fn install_catch(c: &mut Core, token: u64, pid: i32, catch: Option<Catch>) {
    if c.kept_catches.install(token, catch).is_some() {
        tracing::info!("catch: app {pid} changed hands while its catch registered; dropped");
    }
}

/// Try for a catch of app `pid`, which display `id` started and which took
/// none so far.
pub(in crate::control::agent) async fn try_catch(
    core: &Entity<Core>,
    id: DisplayId,
    pid: i32,
    cx: &mut AsyncApp,
) {
    let expected = core.update(cx, |c, _| {
        let ours = c.displays.get(id).is_some_and(|d| d.started.contains(&pid));
        (ours && !c.kept_catches.has(pid)).then(|| expect_catch(c, id, pid))
    });
    let Some((token, authority)) = expected else {
        return;
    };
    let catch = Catch::start_kept(pid, authority).await;
    core.update(cx, |c, _| install_catch(c, token, pid, catch));
}

/// How often `app_followed` looks at an app that keeps making windows.
const FOLLOW_LOOKS: u32 = 4;

/// How long `app_followed` waits for the app's catch to decide the windows
/// it made. A pop-up settles in 150 ms, but a busy app answers late.
const DECIDED_BY: Duration = Duration::from_secs(2);

/// Wait until the window list has each window app `target` made where it
/// belongs (`Made::settles_in`). Returns whether that came by `until`.
async fn windows_settled(
    core: &Entity<Core>,
    to: DisplayId,
    target: WindowTarget,
    until: Instant,
    cx: &mut AsyncApp,
) -> bool {
    loop {
        let rest = core.read_with(cx, |c, _| {
            c.displays.app_to_hand_on(to, target)?;
            let made = c.kept_catches.of(target.pid)?.made();
            made.settles_in(Instant::now())
        });
        let Some(rest) = rest else { return true };
        if Instant::now() >= until {
            return false;
        }
        cx.background_executor().timer(rest).await;
    }
}

/// Whether `on.from` still has a window of the app: there, on its way
/// there, or off screen. `not_its` are windows that went to the user or
/// another session. Blocking.
fn holds_some(on: &AppHandOn, not_its: &HashSet<u32>) -> bool {
    let mut shown = HashSet::new();
    let list = || {
        let all = windows::all();
        shown = windows::on_display_in(on.from, &all)
            .iter()
            .map(|w| w.target.window_id)
            .collect();
        all.iter()
            .filter(|w| w.target.pid == on.target.pid)
            .map(|w| {
                let window = w.target.window_id;
                let at = if shown.contains(&window) {
                    At::From
                } else if !not_its.contains(&window)
                    && windows::display_role(w) == crate::model::DisplayRole::User
                {
                    At::Users
                } else {
                    At::Elsewhere
                };
                (w.target, at)
            })
            .collect()
    };
    on.still_has(list, claims::display_of)
        || windows::held_off_screen(on.from, &on.recorded, &shown, not_its)
            .iter()
            .any(|(w, _)| w.target.pid == on.target.pid && w.target != on.target)
}

/// `place_window` put the window `target` on display `to`, or failed with
/// it there (`landed`): when another display of the session started its app
/// and has no window of it left, `to` started it from now on, with its
/// catch and the rest of its cold start (#702). Otherwise the app's next
/// pop-up on `to` would go to the display it left.
pub(in crate::control::agent) async fn app_followed(
    core: &Entity<Core>,
    to: DisplayId,
    target: WindowTarget,
    landed: bool,
    cx: &mut AsyncApp,
) {
    let pid = target.pid;
    let until = Instant::now() + DECIDED_BY;
    for _ in 0..FOLLOW_LOOKS {
        let made = |c: &Core| c.kept_catches.of(pid).map(Catch::made);
        if !windows_settled(core, to, target, until, cx).await {
            break;
        }
        let found = core.read_with(cx, |c, _| {
            let on = c.displays.app_to_hand_on(to, target)?;
            let d = c.displays.get(on.from)?;
            let not_its: HashSet<u32> = d.returned.iter().chain(&d.given).copied().collect();
            Some((on, not_its, made(c)))
        });
        let Some((on, not_its, made_before)) = found else {
            return;
        };
        let (from, looked) = (on.from, on.clone());
        let holds_some = off(cx, move || holds_some(&looked, &not_its)).await;
        let done = core.update(cx, |c, cx| {
            // What the user made in the app goes with it.
            sync_user_made(c, from);
            let found = Found {
                landed,
                holds_some,
                made_since: Made::moved_on(made_before, made(c)),
            };
            let done = c.displays.hand_on_app(&on, found);
            if done == HandOn::Done {
                followed(c, &on, cx);
            }
            done
        });
        if done != HandOn::LookAgain {
            return;
        }
    }
    tracing::info!(
        "app {pid}: its new windows never settled; it stays with the display that started it"
    );
}

/// What goes on with an app the model just handed on.
fn followed(c: &mut Core, on: &AppHandOn, cx: &mut Context<Core>) {
    let (from, to, pid) = (on.from, on.to, on.target.pid);
    crate::mac::catch::hand_on_cold_start(from, to, pid);
    c.hand_on_cold_starts(pid, (from, on.from_lifetime), (to, on.to_lifetime));
    match c.kept_catches.hand_on(pid, to) {
        Some(hold) => hold.authority().aim_at(to, screen_of(to)),
        None => catch_again(c, to, vec![pid], cx),
    }
    tracing::info!("app {pid}: its last window left display {from}; display {to} has it now");
    cx.notify();
}

/// Keep a launch's catch on an app this display's session started, for as
/// long as the display lives. A running app's catch ends here: its later
/// windows may be the user's.
pub(in crate::control::agent) fn keep_catch(
    core: &Entity<Core>,
    id: DisplayId,
    catch: Option<Catch>,
    cx: &mut AsyncApp,
) {
    let Some(catch) = catch else { return };
    core.update(cx, |c, _| {
        let pid = catch.pid();
        let ours = c.displays.get(id).is_some_and(|d| d.started.contains(&pid));
        if ours && c.kept_catches.installed(pid) {
            // What this one still follows ends with its launch.
            return;
        }
        catch.keep();
        if ours {
            let hold = Hold::new(catch.authority());
            c.kept_catches.keep(id, pid, hold, catch);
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
        let recorded: HashSet<u32> = c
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
pub(in crate::control::agent) fn users_windows(c: &mut Core, id: DisplayId) -> HashSet<u32> {
    sync_user_made(c, id);
    let undecided = c.kept_catches.on(id).flat_map(Catch::undecided);
    let left = c
        .left_alone
        .iter()
        .filter(|(display, _)| *display == id)
        .map(|(_, w)| *w);
    let mut theirs: HashSet<u32> = undecided.chain(left).collect();
    if let Some(d) = c.displays.get(id) {
        theirs.extend(d.user_made.iter().chain(&d.returned).copied());
    }
    theirs
}
