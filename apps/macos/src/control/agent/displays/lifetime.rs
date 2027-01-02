//! Display handles, lifetime checks, and ended-display replies.

use super::super::Args;
use super::super::input::{ensure_still_acting, live_generation};
use super::super::user_display::is_user_display;
use super::super::windows::opened::watch_opened;
use crate::control::server::ControlError;
use crate::core::Core;
use crate::mac::cg;
use crate::model::{DisplayId, EndReason};
use gpui::{AsyncApp, Entity};

/// The display still exists and has not ended, so windows may go onto it.
pub(in crate::control::agent) fn takes_windows(
    core: &Entity<Core>,
    id: DisplayId,
    cx: &mut AsyncApp,
) -> bool {
    core.read_with(cx, |c, _| c.displays.get(id).is_some_and(|d| !d.is_ended()))
}

pub(in crate::control) fn display(
    core: &Entity<Core>,
    p: &Args,
    live: bool,
    cx: &mut AsyncApp,
) -> Result<DisplayId, ControlError> {
    let id = super::super::wire::display_id_arg(p)?;
    let named = super::super::wire::session_key_arg(p);
    let own = |key: Option<&String>| named.is_some() && key == named.as_ref();
    core.read_with(cx, |c, _| match c.displays.get(id) {
        None => match c.displays.endings.get(id) {
            Some(e) => Err(ended_error(
                id,
                e.kind,
                e.reason,
                own(e.session_key.as_ref()),
            )),
            None => {
                if cg::physical_displays().contains(&id) {
                    Err(ControlError::not_found(format!(
                        "screen {id} is not attached; call use_display to attach to it"
                    )))
                } else {
                    Err(missing_display(id))
                }
            }
        },
        Some(d) if live && let Some(reason) = d.ended => Err(ended_error(
            id,
            d.kind,
            reason,
            own(d.owner.as_ref().map(|o| &o.session_key)),
        )),
        Some(_) => Ok(id),
    })
}

/// A live display the user isn't operating.
pub(in crate::control::agent) fn acting_display(
    core: &Entity<Core>,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<DisplayId, ControlError> {
    let id = display(core, p, true, cx)?;
    if core.read_with(cx, |c, _| c.displays.get(id).is_some_and(|d| d.takeover)) {
        return Err(ControlError::takeover(format!(
            "the user is operating display {id}. Call wait_for_control to wait until they hand it back."
        )));
    }
    Ok(id)
}

/// A display the Agent Session may send input to right now.
pub(in crate::control::agent) async fn input_display(
    core: &Entity<Core>,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<DisplayId, ControlError> {
    let id = acting_display(core, p, cx)?;
    if is_user_display(core, id, cx) {
        return Ok(id);
    }
    let session = core.read_with(cx, |c, _| {
        c.displays
            .get(id)
            .and_then(|d| d.session().map(str::to_owned))
    });
    let generation = live_generation(core, id, cx);
    // Remember the windows before the action, so the settle after it can
    // tell which windows the action opened.
    let before = cx
        .background_executor()
        .spawn(async { cg::all_ids() })
        .await;
    // The display may have ended during that read, and its id may be
    // another session's by now, as a Spare reused under it: then nothing
    // is sent, and no action is kept for a display that has none.
    acting_display(core, p, cx)?;
    if !core.read_with(cx, |c, _| c.displays.in_use_by(id, session.as_deref())) {
        return Err(ControlError::not_found(format!(
            "display {id} belongs to another session; call create_display to get yours"
        )));
    }
    // The same session may have ended the display and taken its Spare back
    // under the same id: the baseline is of the display that ended.
    ensure_still_acting(
        core,
        id,
        generation,
        "while the action started; call create_display to get a display",
        cx,
    )?;
    watch_opened(id, before, cx);
    Ok(id)
}

/// No display has this handle, or its phone was removed or switched.
pub(in crate::control::agent) fn missing_display(id: DisplayId) -> ControlError {
    ControlError::not_found(if agent_screen_model::phone::is_phone_handle(id) {
        format!(
            "phone {id} was removed or switched to another connection; call use_display with phone to ask for it"
        )
    } else {
        format!("display {id} does not exist; call create_display again")
    })
}

/// The error for a call on an ended display: why it ended and what to do
/// (#326). One the user closed means they want the agent to stop. `own`:
/// the asking session is the one the display belonged to.
pub(in crate::control::agent) fn ended_error(
    id: DisplayId,
    kind: crate::model::DisplayKind,
    reason: EndReason,
    own: bool,
) -> ControlError {
    ControlError::ended_for(
        agent_screen_model::ended::ended_message(id, kind, reason, own),
        own,
    )
}

/// The error for the asking session's own display that ended during its
/// call, using the captured `(kind, lifetime)` when available so handle reuse
/// cannot lose the original `EndReason`.
pub(in crate::control) fn ended_during_lifetime_in(
    c: &Core,
    id: DisplayId,
    initial: Option<crate::model::Lifetime>,
) -> ControlError {
    let found = if let Some((kind, lifetime)) = initial {
        c.displays
            .ended_reason_for_lifetime(id, lifetime)
            .map(|r| (kind, r))
    } else {
        let kind = c
            .displays
            .get(id)
            .map(|d| d.kind)
            .or_else(|| c.displays.endings.get(id).map(|e| e.kind))
            .unwrap_or(crate::model::DisplayKind::Virtual);
        c.displays.ended_reason(id).map(|r| (kind, r))
    };
    match found {
        Some((kind, reason)) => ended_error(id, kind, reason, true),
        None => ControlError::ended_for(
            format!("display {id} has ended; call create_display for a new one"),
            true,
        ),
    }
}

/// Display `id` is live, and still the one the call began on.
pub(in crate::control) fn still_live_in(
    c: &Core,
    id: DisplayId,
    initial: Option<crate::model::Lifetime>,
) -> Result<(), ControlError> {
    if initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt)) {
        Ok(())
    } else {
        Err(ended_during_lifetime_in(c, id, initial))
    }
}

pub(in crate::control) fn ended_during_lifetime(
    core: &Entity<Core>,
    id: DisplayId,
    initial: Option<crate::model::Lifetime>,
    cx: &AsyncApp,
) -> ControlError {
    core.read_with(cx, |c, _| ended_during_lifetime_in(c, id, initial))
}

/// The error for the asking session's own display that ended during its
/// call.
pub(in crate::control::agent) fn ended_during(
    core: &Entity<Core>,
    id: DisplayId,
    cx: &mut AsyncApp,
) -> ControlError {
    ended_during_lifetime(core, id, None, cx)
}
