//! Finding a phone behind a display handle and checking who holds it.

use crate::control::agent::Args;
use crate::control::server::ControlError;
use crate::core::Core;
use crate::model::{DisplayId, DisplayKind, EndReason};
use agent_screen_model::phone::{PhoneId, PhoneInfo, PhoneSession, owner_matches};
use gpui::{AsyncApp, Entity};
use serde_json::{Value, json};

pub(super) fn session_key(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> String {
    if let Some(key) = p.string("sessionKey").filter(|s| !s.is_empty()) {
        return key;
    }
    core.read_with(cx, |c, _| {
        c.sessions
            .get(&connection)
            .cloned()
            .unwrap_or_else(|| format!("conn-{connection}"))
    })
}

/// The phone display `id` names, when it is a phone handle and no real
/// display has that id.
pub(crate) fn phone_for(core: &Entity<Core>, id: DisplayId, cx: &mut AsyncApp) -> Option<PhoneId> {
    if !agent_screen_model::phone::is_phone_handle(id) {
        return None;
    }
    core.read_with(cx, |c, _| {
        if c.displays.get(id).is_some() {
            return None;
        }
        c.phones.by_handle(id).cloned()
    })
}

fn ended(handle: DisplayId, reason: EndReason, own: bool) -> ControlError {
    ControlError::ended_for(
        agent_screen_model::ended::ended_message(handle, DisplayKind::Phone, reason, own),
        own,
    )
}

/// The session `caller_key` on `connection` holds `phone_id` through, or
/// why it can't use it: the phone left, nobody holds it, or another
/// session does.
fn held<'a>(
    c: &'a Core,
    handle: DisplayId,
    phone_id: &str,
    caller_key: &str,
    connection: u64,
) -> Result<&'a PhoneSession, ControlError> {
    let own = c.phones.was_owned_by(phone_id, caller_key, connection);
    let Some(phone) = c.phones.get(phone_id) else {
        return Err(ended(handle, EndReason::Disconnected, own));
    };
    let Some(owner) = &phone.owner else {
        let reason = if c.phones.kept.contains(phone_id) {
            EndReason::ClosedByUser
        } else {
            EndReason::Finished
        };
        return Err(ended(handle, reason, own));
    };
    if !owner_matches(&owner.session_key, owner.connection, caller_key, connection) {
        let detail = match (phone.purpose.as_deref(), phone.expect_secs) {
            (Some(p), Some(s)) => format!(" ({p}, ~{s}s)"),
            (Some(p), None) => format!(" ({p})"),
            (None, Some(s)) => format!(" (~{s}s)"),
            (None, None) => String::new(),
        };
        return Err(ControlError::invalid(format!(
            "phone {handle} is attached to another agent session ({}{detail}); call use_display with phone to ask the user for it",
            owner.client
        )));
    }
    Ok(phone)
}

/// Like [`held`], and also fails when the attachment changed since
/// `attachment_id`, as after a detach and reattach mid-operation.
pub(super) fn still_held(
    core: &Entity<Core>,
    handle: DisplayId,
    phone_id: &str,
    caller_key: &str,
    connection: u64,
    attachment_id: u64,
    cx: &mut AsyncApp,
) -> Result<(), ControlError> {
    core.read_with(cx, |c, _| {
        let phone = held(c, handle, phone_id, caller_key, connection)?;
        if phone.attachment_id != attachment_id {
            return Err(ended(handle, EndReason::Finished, true));
        }
        Ok(())
    })
}

/// A display method call on a phone handle: the caller and the handle.
pub(super) struct PhoneCall<'a> {
    pub(super) core: &'a Entity<Core>,
    pub(super) connection: u64,
    pub(super) handle: DisplayId,
    pub(super) p: &'a Args<'a>,
}

impl PhoneCall<'_> {
    /// The caller's phone behind the handle, refusing a phone another
    /// session holds and one the user took over (for input). Also returns
    /// the current `attachment_id` so multi-step async operations can
    /// detect a detach+reattach even by the same session.
    pub(super) fn owned(
        &self,
        phone_id: &str,
        input: bool,
        cx: &mut AsyncApp,
    ) -> Result<(PhoneInfo, u64), ControlError> {
        let caller_key = session_key(self.core, self.connection, self.p, cx);
        let (handle, connection) = (self.handle, self.connection);
        self.core.read_with(cx, |c, _| {
            let phone = held(c, handle, phone_id, &caller_key, connection)?;
            if input && phone.takeover {
                return Err(ControlError::takeover(format!(
                    "The user took over {} in the Viewer. Call wait_for_control to wait until they hand it back, or request_control to ask for it.",
                    phone.info.name
                )));
            }
            Ok((phone.info.clone(), phone.attachment_id))
        })
    }

    /// [`Self::owned`] again after an await, failing when the attachment
    /// changed since `attachment_id`.
    pub(super) fn recheck(
        &self,
        phone_id: &str,
        attachment_id: u64,
        input: bool,
        cx: &mut AsyncApp,
    ) -> Result<PhoneInfo, ControlError> {
        let (info, now_att) = self.owned(phone_id, input, cx)?;
        if now_att != attachment_id {
            return Err(ended(self.handle, EndReason::Finished, true));
        }
        Ok(info)
    }
}

/// Every connected phone with its display handle, for `useDisplay`'s
/// replies and errors. A phone seen both over USB and through iPhone
/// Mirroring lists both entries, each naming the other in `samePhoneAs`.
pub(crate) fn phones_json(core: &Entity<Core>, cx: &mut AsyncApp) -> Value {
    core.update(cx, |c, _| {
        let ids: Vec<PhoneId> = c
            .phones
            .ordered()
            .into_iter()
            .map(|p| p.info.id.clone())
            .collect();
        let list: Vec<Value> = ids
            .iter()
            .filter_map(|id| {
                let handle = c.phones.handle(id);
                let phone = c.phones.get(id)?;
                let mut item = phone.to_json();
                item["displayId"] = json!(handle);
                if let Some(other) = c.phones.same_phone(id)
                    && !c.phones.is_dismissed(other)
                {
                    item["samePhoneAs"] = json!(other);
                }
                Some(item)
            })
            .collect();
        Value::Array(list)
    })
}

pub(super) fn with_phones(mut error: ControlError, phones: &Value) -> ControlError {
    if let Some(list) = phones.as_array().filter(|l| !l.is_empty()) {
        let names: Vec<String> = list
            .iter()
            .map(|p| {
                format!(
                    "{} ({}, display_id {})",
                    p["name"].as_str().unwrap_or_default(),
                    p["phoneId"].as_str().unwrap_or_default(),
                    p["displayId"]
                )
            })
            .collect();
        if !error.message.contains("connected:") {
            error.message = format!("{}. Connected phones: {}", error.message, names.join(", "));
        }
    }
    error
}
