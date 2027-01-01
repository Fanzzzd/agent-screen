//! The window of an app that the session already has on a display of its own.

use super::super::Args;
use super::super::displays::lifetime::acting_display;
use super::super::input::{ensure_still_acting, live_generation};
use super::super::screenshot::{display_scale, in_shot};
use super::plan::resolve_app;
use crate::control::off;
use crate::control::server::ControlError;
use crate::core::Core;
use crate::mac::{app, windows};
use crate::model::DisplayId;
use gpui::{AsyncApp, Entity};
use serde_json::{Value, json};
use std::collections::HashSet;

const DURING: &str = "while its app's window was looked up";

/// The front window of `name` on the display asked, or else on the session's
/// latest other Agent Display that has one, and that display's id. Launches
/// and moves nothing.
pub(super) async fn find(
    core: &Entity<Core>,
    p: &Args<'_>,
    name: &str,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let asked = acting_display(core, p, cx)?;
    // The display may end at any await, and another session get it as its own.
    let generation = live_generation(core, asked, cx);
    let path = resolve_app(name, cx).await?;
    ensure_still_acting(core, asked, generation, DURING, cx)?;
    let displays = core.read_with(cx, |c, _| {
        let session = c.displays.get(asked).and_then(|d| d.session());
        let mut ids = session.map_or_else(Vec::new, |key| c.displays.of_session(key));
        ids.reverse();
        ids.sort_by_key(|&id| id != asked);
        ids.into_iter()
            .filter_map(|id| c.displays.get(id))
            .filter(|d| !d.is_user_display())
            .map(|d| {
                let gone: HashSet<u32> = d.returned.iter().chain(d.given.iter()).copied().collect();
                (d.id, c.displays.live_generation(d.id), gone)
            })
            .collect::<Vec<(DisplayId, Option<u64>, HashSet<u32>)>>()
    });
    let found = off(cx, move || {
        let pids = app::processes_of(&path);
        let all = windows::all();
        displays.into_iter().find_map(|(id, lifetime, gone)| {
            windows::on_display_in(id, &all)
                .into_iter()
                .find(|w| {
                    w.layer == 0
                        && pids.contains(&w.target.pid)
                        && !gone.contains(&w.target.window_id)
                })
                .map(|w| (id, lifetime, w))
        })
    })
    .await;
    ensure_still_acting(core, asked, generation, DURING, cx)?;
    let Some((id, lifetime, window)) = found else {
        return Ok(json!({}));
    };
    ensure_still_acting(core, id, lifetime, DURING, cx)?;
    let scale = display_scale(core, id, cx);
    Ok(json!({ "displayId": id, "window": in_shot(window.json(), scale) }))
}
