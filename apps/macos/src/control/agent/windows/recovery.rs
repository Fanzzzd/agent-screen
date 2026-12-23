//! Recovers minimized, hidden, off-screen, or closed windows.

use super::super::access::handover::hand_over;
use super::super::access::request::NOW_ON_SCREEN;
use super::super::displays::lifetime::ended_during_lifetime;
use super::super::launch::{Start, launch};
use super::frame_window;
use super::strays::{AppIds, Holders, is_named};
use crate::control::server::{ControlError, Reply};
use crate::core::Core;
use crate::mac::{app, ax, cg, windows};
use crate::model::{DisplayId, FrameRequest, WindowTarget};
use agent_screen_model::access::{Authority, Refusal};
use agent_screen_model::bring_out::Refusal as BringOutRefusal;
use agent_screen_model::placement::{AppSighting, Holder, NamedApp, PutAway, WindowSighting};
use agent_screen_model::{access, placement};
use gpui::{AsyncApp, Entity};
use serde_json::{Map, Value, json};

/// The user's document windows that match and that `place_window` brings
/// onto a display itself, since the user can't see them where they are
/// (#221, #413): minimized, hidden with their app, or on another Space,
/// best first. Those `bring_out::plan` refuses, as the front app's minimized
/// window, are left out; when that leaves none, why. Blocking.
pub(in crate::control::agent) fn put_away_candidates(
    wanted: Option<i64>,
    matcher: Option<&NamedApp>,
) -> Result<Vec<(windows::Window, Option<String>)>, BringOutRefusal> {
    let mut ids = AppIds::default();
    let away = windows::put_away(|w| {
        w.layer == 0
            && windows::display_role(w).accepts_window_request()
            && is_named(w, wanted, matcher, &mut ids)
    });
    let keys: Vec<(u32, PutAway)> = away
        .iter()
        .map(|(w, why)| (w.target.window_id, *why))
        .collect();
    let mut refused = None;
    let mut out = Vec::new();
    for i in agent_screen_model::bring_out::preference(&keys) {
        let (w, why) = (&away[i].0, away[i].1);
        let allowed = match why {
            PutAway::Minimized | PutAway::Hidden => agent_screen_model::bring_out::plan(
                why == PutAway::Minimized,
                &windows::app_state(w.target, None),
            )
            .map(|_| ()),
            // Whether it comes on screen on the display's Space shows only
            // once it moves (`windows::from_other_space_if`).
            _ => Ok(()),
        };
        match allowed {
            Ok(()) => out.push((w.clone(), ids.of(w.target.pid).1.clone())),
            Err(refusal) => refused = refused.or(Some(refusal)),
        }
    }
    match refused {
        Some(refusal) if out.is_empty() => Err(refusal),
        _ => Ok(out),
    }
}

/// What came of bringing put-away windows onto a display for an agent with
/// no Window Request (`recover_onto`, ADR 0007).
pub(in crate::control::agent) enum Recovery {
    /// One came: the hand-over's reply, and the window.
    Placed(Map<String, Value>, WindowTarget),
    /// Those at these indices need the user's word: a Protected App's while
    /// No restrictions is off, a Kept Window, one the user took back, or
    /// one another session holds. Any earlier try's error.
    NeedsConsent(Vec<usize>, Option<ControlError>),
    /// Every try failed: the last error.
    Failed(Option<ControlError>),
}

/// Bring the first of `candidates`, windows that aren't on the user's
/// screen (minimized, hidden or on another Space), onto display `id` as a
/// Handover the agent needs no Window Request for, in every Autonomy Mode
/// (ADR 0007, #413): the user can't see the window where it is. A Protected
/// App's window, unless No restrictions is on, a Kept Window and one the
/// user took back keep the consent flow.
pub(in crate::control::agent) async fn recover_onto(
    core: &Entity<Core>,
    id: DisplayId,
    initial: Option<crate::model::Lifetime>,
    candidates: &[(windows::Window, Option<String>)],
    cx: &mut AsyncApp,
) -> Result<Recovery, ControlError> {
    let unrestricted = crate::autonomy::unrestricted();
    let mut consent = Vec::new();
    let mut last = None;
    for (i, (w, bundle)) in candidates.iter().enumerate() {
        let target = w.target;
        let (protected, kept, allowed) = core.read_with(cx, |c, _| {
            (
                c.autonomy.protected(bundle.as_deref()),
                c.autonomy.kept.contains(target.window_id),
                c.displays.may_hand_over(id, target, &Authority::Recover),
            )
        });
        if (protected && !unrestricted) || kept {
            consent.push(i);
            continue;
        }
        match allowed {
            Ok(()) => {}
            Err(Refusal::Takeover) => {
                return Err(ControlError::takeover(Refusal::Takeover.message(&w.app)));
            }
            Err(Refusal::Ended) => return Err(ended_during_lifetime(core, id, initial, cx)),
            Err(_) => {
                consent.push(i);
                continue;
            }
        }
        tracing::info!(
            "display {id}: window {} ({}) is off the user's screen; recovering it",
            target.window_id,
            w.app
        );
        match hand_over(
            core,
            id,
            initial,
            w.clone(),
            Authority::Recover,
            None,
            None,
            cx,
        )
        .await
        {
            Ok(reply) => return Ok(Recovery::Placed(reply, target)),
            // The user can see it now: theirs to give, as any window on
            // their screen.
            Err(e) if e.code == NOW_ON_SCREEN => {
                tracing::info!(
                    "display {id}: window {} came onto the user's screen before it moved; it needs their word",
                    target.window_id
                );
                consent.push(i);
            }
            Err(e) => {
                tracing::info!(
                    "display {id}: window {} didn't come onto the display: {e:?}",
                    target.window_id
                );
                last = Some(e);
            }
        }
    }
    Ok(if consent.is_empty() {
        Recovery::Failed(last)
    } else {
        Recovery::NeedsConsent(consent, last)
    })
}

/// A running app's windows, sorted for a reopen (`launch::windowless`),
/// with its windows on screen and every window id now (#413). Only level-0
/// windows count; one on screen counts as open once bigger than a helper.
/// Blocking.
pub(in crate::control::agent) fn probe_windowless(
    pid: i32,
) -> (
    agent_screen_model::launch::Windowless,
    Vec<u32>,
    std::collections::HashSet<u32>,
) {
    use agent_screen_model::launch::AppWindow;
    let open: std::collections::HashSet<u32> = cg::on_screen_ids_where(|p, layer, b| {
        p == pid && layer == 0 && b.width > 40.0 && b.height > 40.0
    })
    .into_iter()
    .collect();
    let shown = cg::on_screen_ids();
    let ax_map: std::collections::HashMap<u32, bool> =
        ax::windows_minimized(pid).into_iter().collect();
    let hidden = app::is_hidden(pid);
    let windows: Vec<AppWindow> = cg::windows_of(pid)
        .into_iter()
        .filter(|w| w.layer == 0)
        .filter(|w| open.contains(&w.target.window_id) || !shown.contains(&w.target.window_id))
        .map(|w| {
            let wid = w.target.window_id;
            let on_screen = open.contains(&wid);
            let ax = ax_map.get(&wid).copied();
            let away = (!on_screen).then(|| {
                let (held, unshown) = cg::spaces(wid);
                let spaces = if held < 0 || unshown < 0 { -1 } else { unshown };
                PutAway::of(ax.is_some(), ax.unwrap_or(false), hidden, spaces)
            });
            AppWindow {
                window: wid,
                on_screen,
                ax,
                away,
                width: w.bounds.width,
                height: w.bounds.height,
            }
        })
        .collect();
    let mut on_screen: Vec<u32> = open.into_iter().collect();
    on_screen.sort_unstable();
    (
        agent_screen_model::launch::windowless(&windows),
        on_screen,
        cg::all_ids(),
    )
}

/// The running app `place_window` reopens onto the display (#413): the one
/// window `wanted` belongs to, or the app the agent named, when it runs as
/// one process with no window on screen anywhere. Its pid, bundle and
/// name. Blocking.
pub(in crate::control::agent) fn closed_app(
    wanted: Option<i64>,
    named: Option<&(NamedApp, Option<access::AppId>)>,
) -> Option<(i32, std::path::PathBuf, String)> {
    let own = crate::num::own_pid();
    let mut pids: Vec<i32> = match (wanted, named) {
        (Some(window), _) => cg::all_windows()
            .into_iter()
            .filter(|w| i64::from(w.target.window_id) == window)
            .map(|w| w.target.pid)
            .collect(),
        (None, Some((named, found))) => {
            let by_bundle: Vec<i32> = found
                .iter()
                .flat_map(|f| app::pids_of_bundle_id(&f.bundle_id))
                .collect();
            if by_bundle.is_empty() {
                cg::all_windows()
                    .into_iter()
                    .filter(|w| named.is_owner(&w.owner_name))
                    .map(|w| w.target.pid)
                    .collect()
            } else {
                by_bundle
            }
        }
        (None, None) => Vec::new(),
    };
    pids.sort_unstable();
    pids.dedup();
    pids.retain(|&p| p != own);
    let [pid] = pids[..] else {
        return None;
    };
    let open = cg::on_screen_ids_where(|p, layer, b| {
        p == pid && layer == 0 && b.width > 40.0 && b.height > 40.0
    });
    if !open.is_empty() {
        return None;
    }
    let bundle = app::bundle_of(pid)?;
    let name = app::name(pid).unwrap_or_else(|| bundle.display().to_string());
    Some((pid, bundle, name))
}

/// Reopen a running app whose window is closed onto display `id`, as
/// `launch_app` does for it, and give the window the frame the agent asked
/// for (#413): `place_window` never sends the agent to ask the user for a
/// Dock click. For a `wanted` window id, only that window answers, and the
/// app is never asked for a new window in its place.
#[expect(
    clippy::too_many_arguments,
    reason = "window reopen recovery threads display, session, window target, and placement options"
)]
pub(in crate::control::agent) async fn reopen_for_place(
    core: &Entity<Core>,
    id: DisplayId,
    initial: Option<crate::model::Lifetime>,
    pid: i32,
    bundle: std::path::PathBuf,
    name: String,
    wanted: Option<i64>,
    asked: FrameRequest,
    earlier: Option<ControlError>,
    cx: &mut AsyncApp,
) -> Reply {
    tracing::info!("display {id}: {name} has no window on screen; reopening it onto the display");
    let reopen_only = wanted.and_then(|w| u32::try_from(w).ok());
    let launched = launch(
        core,
        (id, initial.map(|(_, lifetime)| lifetime)),
        &bundle.to_string_lossy(),
        None,
        &Start::reopen(reopen_only, pid),
        cx,
    )
    .await?;
    let window = match launched.window {
        Some(window) if reopen_only.is_none_or(|w| w == window.target.window_id) => window,
        Some(other) => {
            return Err(ControlError::failed(format!(
                "{name} showed window {} instead of window {}: that window stays where it is",
                other.target.window_id,
                wanted.unwrap_or_default()
            )));
        }
        None => {
            if let Some(err) = earlier {
                return Err(err);
            }
            return Err(ControlError::failed(match launched.reason {
                Some("user_intervened") => {
                    "the user used the app before its window reached the display; it stays with them"
                        .to_string()
                }
                Some("reopen_needs_consent") => format!(
                    "{name} is running with no window open, and its window is a Protected App's or one the user keeps or took back, so Agent Screen didn't reopen it. Ask the user to open it, then call place_window again: it then asks them for it"
                ),
                Some("reopen_failed") if reopen_only.is_some() => format!(
                    "{name} is running and window {} isn't open: reopening the app didn't show that window. Call place_window with app {name} for the window it shows now",
                    wanted.unwrap_or_default()
                ),
                why => format!(
                    "{name} is running with no window on screen, and reopening it showed none ({}): it answered neither the reopen event, open -g, nor its Window menu",
                    why.unwrap_or("no window came")
                ),
            }));
        }
    };
    let alive = core.read_with(cx, |c, _| {
        initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt))
    });
    if !alive {
        return Err(ended_during_lifetime(core, id, initial, cx));
    }
    let mut reply = frame_window(core, id, initial, window.target, asked, cx).await?;
    reply.insert("windowId".into(), json!(window.target.window_id));
    reply.insert("reopened".into(), json!(true));
    Ok(reply)
}

/// Why the off-screen windows `away` returned aren't on screen: the most
/// telling reason among them.
fn why_off_screen(away: &[(windows::Window, PutAway)]) -> Option<PutAway> {
    away.iter()
        .map(|(_, why)| *why)
        .min_by_key(|why| why.rank())
}

/// `place_window`'s `not_found` for a window id that is no stray and no
/// window of the user's on screen: where the window is. It names the app
/// only for a window on the user's screen. Blocking.
pub(in crate::control::agent) fn no_such_window(id: i64, holders: &Holders) -> String {
    let hosted_panels = windows::hosted_panel_ids();
    let on_screen = windows::all()
        .into_iter()
        .find(|w| i64::from(w.target.window_id) == id);
    let mut label = None;
    let sighting = match on_screen {
        Some(w) if hosted_panels.contains(&w.target.window_id) => {
            if windows::display_role(&w).accepts_window_request() {
                WindowSighting::HostedPanel {
                    app: Some(w.app),
                    holder: None,
                }
            } else {
                let (holder, name) = holders.at_named(w.target.window_id, &w.bounds);
                label = name;
                let app =
                    (!matches!(holder, Holder::OtherSession | Holder::Other)).then_some(w.app);
                WindowSighting::HostedPanel {
                    app,
                    holder: Some(holder),
                }
            }
        }
        Some(w) if w.layer != 0 && windows::display_role(&w).accepts_window_request() => {
            WindowSighting::NotDocument { app: w.app }
        }
        Some(w) if !windows::display_role(&w).accepts_window_request() => {
            let (holder, name) = holders.at_named(w.target.window_id, &w.bounds);
            label = name;
            WindowSighting::OnAgentDisplay(holder)
        }
        // It left the list between the two reads.
        Some(_) => WindowSighting::OffScreen(PutAway::Unknown),
        None => match cg::on_screen_windows()
            .into_iter()
            .find(|w| i64::from(w.target.window_id) == id)
        {
            // On screen, but a window place_window never offers: a menu,
            // a floating window above the panel levels, a small one, or
            // Agent Screen's own.
            Some(w) => {
                let window = windows::Window {
                    target: w.target,
                    app: w.owner_name,
                    title: w.title,
                    bounds: w.bounds,
                    layer: w.layer,
                    off_display: false,
                };
                if windows::display_role(&window).accepts_window_request() {
                    WindowSighting::NotDocument { app: window.app }
                } else {
                    let (holder, name) = holders.at_named(window.target.window_id, &window.bounds);
                    label = name;
                    WindowSighting::OnAgentDisplay(holder)
                }
            }
            None if u32::try_from(id).is_ok_and(|i| cg::all_ids().contains(&i)) => {
                let away = windows::put_away(|w| i64::from(w.target.window_id) == id);
                WindowSighting::OffScreen(why_off_screen(&away).unwrap_or(PutAway::Unknown))
            }
            None => WindowSighting::Gone,
        },
    };
    placement::no_window_named(id, &sighting, label.as_deref())
}

/// `place_window`'s `not_found` for an app no stray and no window of the
/// user's on screen matched: why its windows on screen weren't offered,
/// or what was searched. Blocking.
pub(in crate::control::agent) fn no_app_window(
    display: DisplayId,
    text: &str,
    named: &NamedApp,
    found: Option<access::AppId>,
    holders: &Holders,
) -> String {
    let hosted_panels = windows::hosted_panel_ids();
    let mut ids = AppIds::default();
    let mine: Vec<windows::Window> = windows::all()
        .into_iter()
        .filter(|w| is_named(w, None, Some(named), &mut ids))
        .collect();
    let (hosted, movable): (Vec<&windows::Window>, Vec<&windows::Window>) = mine
        .iter()
        .partition(|w| hosted_panels.contains(&w.target.window_id));
    let online = windows::online_display_areas();
    // A movable document window that matched yet wasn't offered is on an Agent
    // Display. Out-of-process hosted panels are excluded so an unmovable open
    // or save panel is never reported as an already-placed document window.
    let documents: Vec<&windows::Window> = movable
        .iter()
        .copied()
        .filter(|w| w.layer == 0 && !windows::display_role(w).accepts_window_request())
        .collect();
    let mut holder_labels: Option<(String, usize)> = None;
    let sighting = if let Some(here) = documents.iter().find(|w| {
        agent_screen_model::arrangement::effective_agent_display(
            &w.bounds,
            &online,
            windows::recorded_owner(w.target.window_id),
        )
        .is_some_and(|(owner, _)| owner == display)
    }) {
        AppSighting::OnThisDisplay {
            window_id: here.target.window_id,
        }
    } else if !documents.is_empty() {
        let resolved: Vec<(Holder, Option<String>)> = documents
            .iter()
            .map(|w| holders.at_named(w.target.window_id, &w.bounds))
            .collect();
        holder_labels =
            placement::join_holder_labels(resolved.iter().filter_map(|(_, l)| l.as_deref()));
        AppSighting::OnAgentDisplay(Holder::of_all(resolved.into_iter().map(|(h, _)| h)))
    } else if let Some(w) = movable
        .iter()
        .find(|w| windows::display_role(w).accepts_window_request())
    {
        AppSighting::OnlyPanels {
            name: w.app.clone(),
        }
    } else if !hosted.is_empty() {
        let name = hosted[0].app.clone();
        let on_user_screen = hosted
            .iter()
            .any(|w| windows::display_role(w).accepts_window_request());
        let holder = if on_user_screen {
            None
        } else {
            let resolved: Vec<(Holder, Option<String>)> = hosted
                .iter()
                .map(|w| holders.at_named(w.target.window_id, &w.bounds))
                .collect();
            holder_labels =
                placement::join_holder_labels(resolved.iter().filter_map(|(_, l)| l.as_deref()));
            Some(Holder::of_all(resolved.into_iter().map(|(h, _)| h)))
        };
        AppSighting::OnlyHostedPanels { name, holder }
    } else if !movable.is_empty() {
        let resolved: Vec<(Holder, Option<String>)> = movable
            .iter()
            .map(|w| holders.at_named(w.target.window_id, &w.bounds))
            .collect();
        holder_labels =
            placement::join_holder_labels(resolved.iter().filter_map(|(_, l)| l.as_deref()));
        AppSighting::OnAgentDisplay(Holder::of_all(resolved.into_iter().map(|(h, _)| h)))
    } else {
        // A window anywhere, hidden or on another Space, names its app by
        // its owner name, which the app's own name may not be.
        let running = found
            .as_ref()
            .filter(|f| app::is_running(&f.bundle_id))
            .map(|f| f.name.clone())
            .or_else(|| {
                cg::all_windows()
                    .into_iter()
                    .find(|w| named.is_owner(&w.owner_name))
                    .map(|w| w.owner_name)
            });
        // Its windows that exist off screen say why none is on it (#221).
        let away = running.as_ref().map(|_| {
            let mut ids = AppIds::default();
            windows::put_away(|w| w.layer == 0 && is_named(w, None, Some(named), &mut ids))
        });
        match (running, found) {
            (Some(name), _) => match away.as_deref().and_then(why_off_screen) {
                Some(why) => AppSighting::PutAway { name, why },
                None => AppSighting::NoWindow { name },
            },
            (None, Some(found)) => AppSighting::NotRunning { name: found.name },
            (None, None) => AppSighting::Unknown,
        }
    };
    placement::no_app_window_named(
        text,
        &sighting,
        holder_labels.as_ref().map(|(s, n)| (s.as_str(), *n)),
    )
}
