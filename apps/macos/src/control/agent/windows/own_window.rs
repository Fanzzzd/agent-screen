//! A window the session already has on a display of its own.

use super::super::Args;
use super::super::input::ensure_still_acting;
use super::super::launch::plan::resolve_app;
use super::super::wire::{self, OwnWindow};
use crate::control::off;
use crate::control::server::ControlError;
use crate::core::Core;
use crate::mac::{app, windows};
use crate::model::{DisplayId, WindowTarget};
use gpui::{AsyncApp, Entity};
use serde_json::{Value, json};
use std::collections::HashSet;

/// Where a live Agent Display's windows are looked for.
struct Place {
    id: DisplayId,
    lifetime: Option<u64>,
    /// Taken back by the user or given to another session.
    gone: HashSet<u32>,
    recorded: Vec<WindowTarget>,
}

/// The display that has the window `own` names, `first` before the session's
/// others and then the latest first, the window, and the one in front there.
/// For an app its front window. Moves nothing and is no use of a display, so
/// one about to end still does.
pub(in crate::control::agent) async fn find(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    own: OwnWindow,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let named = wire::session_key_arg(p);
    let Some(session) = core.read_with(cx, |c, _| {
        named.or_else(|| c.sessions.get(&connection).cloned())
    }) else {
        return Ok(json!({}));
    };
    let path = match &own.app {
        Some(app) => Some(resolve_app(app, cx).await?),
        None => None,
    };
    let places: Vec<Place> = core.read_with(cx, |c, _| {
        let mut ids = c.displays.of_session(&session);
        ids.reverse();
        ids.sort_by_key(|&id| Some(id) != own.first);
        ids.into_iter()
            .filter_map(|id| c.displays.get(id))
            .filter(|d| d.is_live() && !d.is_user_display())
            .map(|d| Place {
                id: d.id,
                lifetime: c.displays.live_generation(d.id),
                gone: d.returned.iter().chain(d.given.iter()).copied().collect(),
                recorded: d.records.values().map(|r| r.target).collect(),
            })
            .collect()
    });
    let found = off(cx, move || {
        let pids = path.map(|path| app::processes_of(&path));
        let all = windows::all();
        places.into_iter().find_map(|place| {
            let shown: Vec<_> = windows::on_display_in(place.id, &all)
                .into_iter()
                .filter(|w| !place.gone.contains(&w.target.window_id))
                .collect();
            let window = match (&pids, own.window) {
                (Some(pids), _) => shown
                    .iter()
                    .find(|w| w.layer == 0 && pids.contains(&w.target.pid))
                    .map(|w| w.target.window_id),
                (None, Some(window)) => {
                    let ids: HashSet<u32> = shown.iter().map(|w| w.target.window_id).collect();
                    // One that shows nowhere now, as minimized, is still its own.
                    let hidden = || {
                        let Place {
                            id, recorded, gone, ..
                        } = &place;
                        let held = windows::held_off_screen(*id, recorded, &ids, gone);
                        held.iter().any(|(w, _)| w.target.window_id == window)
                    };
                    (ids.contains(&window) || hidden()).then_some(window)
                }
                (None, None) => None,
            }?;
            let front = shown.first().map(|w| w.target.window_id);
            Some((place.id, place.lifetime, window, front))
        })
    })
    .await;
    let Some((id, lifetime, window, front)) = found else {
        return Ok(json!({}));
    };
    // The display may have ended meanwhile, and another session got it.
    ensure_still_acting(core, id, lifetime, "while its window was looked up", cx)?;
    Ok(json!({ "displayId": id, "windowId": window, "frontWindowId": front }))
}
