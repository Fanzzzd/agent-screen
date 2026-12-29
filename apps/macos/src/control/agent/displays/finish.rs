//! Ends a display by itself once its agent, whose last action there named
//! what becomes of the windows, leaves it alone.

use super::super::Args;
use super::end::end_display;
use crate::control::off;
use crate::control::server::ControlError;
use crate::core::Core;
use crate::mac::windows;
use agent_screen_model::model::Finish;
use gpui::{AsyncApp, Entity};
use serde_json::{Map, Value, json};
use std::time::Duration;

/// Longer than a model takes to read the last screenshot and act on it.
const IDLE: Duration = Duration::from_secs(60);

fn idle() -> Duration {
    if cfg!(debug_assertions)
        && let Some(ms) = std::env::var("AGENTSCREEN_FINISH_IDLE_MS")
            .ok()
            .and_then(|v| v.parse().ok())
    {
        return Duration::from_millis(ms);
    }
    IDLE
}

pub(in crate::control::agent) async fn finish_display(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let id = super::super::display(core, p, true, cx)?;
    let disposition = super::super::wire::disposition_arg(p)?;
    let ended = || ControlError::not_found(format!("display {id} has ended"));
    let (last, session) = core
        .read_with(cx, |c, _| {
            let session = c.displays.get(id)?.session()?.to_string();
            Some((c.displays.last_call(id)?, session))
        })
        .ok_or_else(ended)?;
    let shown: Vec<_> = off(cx, move || windows::on_display(id))
        .await
        .into_iter()
        .map(|w| w.target)
        .collect();
    let finished = core.update(cx, |c, cx| {
        cx.notify();
        c.displays.finish(id, last, disposition, &shown)
    });
    if !finished {
        return Err(ControlError::failed(
            "another call used it meanwhile; pass finish on the last one, or call end_display",
        ));
    }
    let core = core.downgrade();
    cx.spawn(async move |cx| {
        let end = Map::from_iter([
            ("displayId".to_string(), json!(id)),
            ("sessionKey".to_string(), json!(session)),
        ]);
        loop {
            cx.background_executor().timer(idle()).await;
            let Some(core) = core.upgrade() else {
                return;
            };
            match core.read_with(cx, |c, _| c.displays.finish_due(id, last)) {
                Finish::Off => return,
                Finish::Later => {}
                Finish::Now => {
                    // Fails when the display came into use again meanwhile.
                    end_display(&core, connection, &Args::new(&end), Some(last), cx)
                        .await
                        .ok();
                }
            }
        }
    })
    .detach();
    Ok(json!({}))
}
