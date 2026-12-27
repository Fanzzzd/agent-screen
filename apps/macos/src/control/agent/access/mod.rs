//! Window Authorization and control handed back by the user.

pub(super) mod ask;
mod current_window;
pub(super) mod handover;
pub(super) mod held;
mod mode_grant;
pub(super) mod request;
pub(super) mod transfer;
mod wait;

use super::Args;
use super::displays::lifetime::display;
use super::screenshot::encode_shot;
use crate::control::off;
use crate::control::server::ControlError;
use crate::control::server::cast;
use crate::core::Core;
use crate::mac::screenshot::Format;
use crate::mac::{app, screenshot, windows};
use crate::model::{DEFAULT_SIZE, DisplayId, shot_scale};
use agent_screen_model::access;
use agent_screen_model::access::{ChatAction, Instruction};
use gpui::{AsyncApp, Entity};
use serde_json::{Map, Value, json};

/// Error answered when a newer `place_window` request supersedes an in-flight one.
pub(in crate::control) fn withdrawn_error(app: &str) -> ControlError {
    ControlError::failed(format!(
        "your request for the {app} window was withdrawn: you asked for another window"
    ))
}

/// Error answered when the window left for another display while `phase`.
fn moved_error(app: &str, phase: &str) -> ControlError {
    ControlError::failed(format!(
        "the {app} window moved to another display while {phase}, so nothing moved. Call list_windows on your displays, then place_window again"
    ))
}

/// Error answered when the window closed while `phase`.
fn closed_error(app: &str, phase: &str) -> ControlError {
    ControlError::failed(format!("the {app} window closed while {phase}"))
}

/// A wait for control's look at display `id` after a Done Signal: the
/// whole display, as a screenshot call gives it. None when it can't be
/// taken; the wait still tells the news.
pub(super) fn look_at(
    core: &Entity<Core>,
    id: DisplayId,
    cx: &mut AsyncApp,
) -> impl Future<Output = Option<Value>> + use<> {
    let size = core
        .read_with(cx, |c, _| c.displays.get(id).map(|d| (d.width, d.height)))
        .unwrap_or(DEFAULT_SIZE);
    let scale = shot_scale(size);
    let pixels = ((size.0 * scale).round(), (size.1 * scale).round());
    let shot = cx.background_executor().spawn(async move {
        screenshot::display(id, pixels, Format::Jpeg, None).map(|shot| encode_shot(&shot))
    });
    async move {
        match shot.await {
            Ok(shot) => {
                let mut shot = shot.into_json();
                shot["scale"] = json!(scale);
                Some(shot)
            }
            Err(e) => {
                tracing::info!("display {id}: no screenshot for the Done Signal: {e}");
                None
            }
        }
    }
}

fn agent_resumed_note(signal_tag: &str) -> Value {
    json!({ "action": "agentResumed", "signal": signal_tag })
}

/// requestControl with `resume`: the agent ends the Takeover itself after
/// a Done Signal, having seen its step done (ADR 0027). The user sees the
/// Resumed card with Take Over.
pub(super) fn resume_control(
    core: &Entity<Core>,
    id: DisplayId,
    signal: u64,
    why: String,
    cx: &mut AsyncApp,
) -> Value {
    use agent_screen_model::takeover_end::Refused;
    let resumed = core.update(cx, |c, cx| c.agent_resume(id, signal, &why, cx));
    match resumed {
        Ok(signal) => {
            crate::mac::recording::note(id, agent_resumed_note(signal.tag()));
            crate::control::ui_bridge::agent_resumed(id, why, cx);
            json!({ "resumed": true, "signal": signal.tag() })
        }
        Err(refused) => {
            tracing::info!(
                "display {id}: the agent's resume was refused: {}",
                refused.tag()
            );
            let mut out = json!({ "resumed": false, "refused": refused.tag() });
            if let Refused::RecentInput(ago) = refused {
                out["inputSecondsAgo"] = json!(ago.as_secs_f64());
            }
            out
        }
    }
}

/// requestControl on the user's word: hand the display back, or take it
/// over for them. The same actions as the Viewer's buttons.
pub(super) fn chat_control(
    core: &Entity<Core>,
    id: DisplayId,
    words: &str,
    to_user: bool,
    cx: &mut AsyncApp,
) -> Value {
    let action = if to_user {
        ChatAction::Pause
    } else {
        ChatAction::HandBack
    };
    let changed = core.update(cx, |c, cx| {
        let changed = if to_user {
            c.take_over(id, cx)
        } else {
            c.hand_back(id, cx)
        };
        if let Some(access) = c.displays.access_mut(id) {
            access.last = Some(Instruction {
                action,
                text: words.to_string(),
            });
        }
        cx.notify();
        changed
    });
    tracing::info!(
        "display {id}: {} on the user's words as the agent relayed them: {words:?} (changed: {changed})",
        action.as_str()
    );
    json!({
        "control": if to_user { "user" } else { "agent" },
        "changed": changed,
    })
}

/// The session's Window Access as the agent and scripts read it from
/// display `id`, with that display's Handovers and pause.
fn access_status(c: &Core, id: DisplayId) -> Value {
    let none = access::Access::default();
    let access = c.displays.access(id).unwrap_or(&none);
    let Some(d) = c.displays.get(id) else {
        return json!({ "scope": "none", "apps": [], "paused": false, "excluded": [], "handovers": [], "lastInstruction": null });
    };
    let shown = windows::all();
    let handovers: Vec<Value> = d
        .handovers()
        .into_iter()
        .map(|t| {
            let w = shown.iter().find(|w| w.target.window_id == t.window_id);
            json!({
                "windowId": t.window_id,
                "app": w.map(|w| w.app.clone()),
                "title": w.map(|w| w.title.clone()),
            })
        })
        .collect();
    json!({
        "scope": access.scope_name(),
        "apps": access.apps().iter().map(|a| json!({ "bundleId": a.bundle_id, "name": a.name })).collect::<Vec<_>>(),
        "paused": d.access_paused(),
        "excluded": access.excluded,
        "handovers": handovers,
        "lastInstruction": access.last.as_ref().map(|i| json!({ "action": i.action.as_str(), "text": i.text })),
    })
}

/// `window_access`: grant, revoke, return or status, on the user's word.
pub(super) async fn window_access(
    core: &Entity<Core>,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let id = display(core, p, true, cx)?;
    let super::wire::WindowAccessParams {
        action,
        words,
        all,
        apps,
        window_id,
    } = super::wire::window_access_params(p)?;
    let ask = AccessAsk {
        core,
        id,
        words,
        all,
        apps,
        window_id,
        action: &action,
    };
    let extra = match action.as_str() {
        "status" => Map::new(),
        "grant" => ask.grant(cx).await?,
        "revoke" => ask.revoke(cx).await?,
        "return" => ask.give_back(cx).await?,
        other => {
            return Err(ControlError::invalid(format!(
                "action must be grant, revoke, return or status, not {other}"
            )));
        }
    };
    let mut status = core.read_with(cx, |c, _| access_status(c, id));
    if let Value::Object(map) = &mut status {
        map.extend(extra);
    }
    Ok(status)
}

struct AccessAsk<'a> {
    core: &'a Entity<Core>,
    id: DisplayId,
    words: Option<String>,
    all: bool,
    apps: Vec<String>,
    window_id: Option<i64>,
    action: &'a str,
}

impl AccessAsk<'_> {
    fn need_words(&self) -> Result<String, ControlError> {
        self.words.clone().ok_or_else(|| {
            ControlError::invalid(format!(
                "{} needs userInstruction: the user's words from the chat",
                self.action
            ))
        })
    }

    async fn grant(&self, cx: &mut AsyncApp) -> Result<Map<String, Value>, ControlError> {
        let Self {
            core,
            id,
            all,
            ref apps,
            ..
        } = *self;
        let mut extra = Map::new();
        let words = self.need_words()?;
        let resolved = if all {
            None
        } else {
            if apps.is_empty() {
                return Err(ControlError::invalid("grant needs apps or all"));
            }
            let names = apps.clone();
            let found = off(cx, move || {
                names
                    .into_iter()
                    .map(|n| app::identify(&n).ok_or(n))
                    .collect::<Vec<_>>()
            })
            .await;
            let missing: Vec<String> = found.iter().filter_map(|f| f.clone().err()).collect();
            if !missing.is_empty() {
                return Err(ControlError::not_found(format!(
                    "no app named {} on this Mac; nothing was granted. Use the app's name as the Dock shows it, or its bundle id",
                    missing.join(", ")
                )));
            }
            Some(found.into_iter().filter_map(Result::ok).collect::<Vec<_>>())
        };
        let changed = core.update(cx, |c, cx| {
            let access = c.displays.access_mut(id)?;
            let before = access.scope.clone();
            match resolved.clone() {
                None => access.grant_all(),
                Some(list) => access.grant_apps(list),
            }
            access.last = Some(Instruction {
                action: ChatAction::Grant,
                text: words.clone(),
            });
            let changed = access.scope != before;
            cx.notify();
            Some(changed)
        });
        tracing::info!(
            "display {id}: window access granted for {} on the user's words as the agent relayed them: {words:?}",
            if all {
                "all apps".to_string()
            } else {
                apps.join(", ")
            }
        );
        extra.insert("changed".into(), json!(changed.unwrap_or(false)));
        Ok(extra)
    }

    async fn revoke(&self, cx: &mut AsyncApp) -> Result<Map<String, Value>, ControlError> {
        let Self {
            core,
            id,
            ref apps,
            ref words,
            ..
        } = *self;
        let mut extra = Map::new();
        let granted: Vec<(String, Option<String>)> = core.read_with(cx, |c, _| {
            let access = c.displays.access(id).cloned();
            apps.iter()
                .map(|a| (a.clone(), access.as_ref().and_then(|x| x.granted_id(a))))
                .collect()
        });
        // Names the grant doesn't hold by name: their bundle ids.
        let ids: Vec<String> = off(cx, move || {
            granted
                .into_iter()
                .map(|(name, id)| {
                    id.or_else(|| app::identify(&name).map(|a| a.bundle_id))
                        .unwrap_or(name)
                })
                .collect()
        })
        .await;
        let changed = core.update(cx, |c, cx| {
            let access = c
                .displays
                .access_mut(id)
                .ok_or_else(|| ControlError::failed("the display has ended"))?;
            let changed = access
                .revoke((!ids.is_empty()).then_some(ids.as_slice()))
                .map_err(ControlError::invalid)?;
            if let Some(text) = words.clone() {
                access.last = Some(Instruction {
                    action: ChatAction::Revoke,
                    text,
                });
            }
            cx.notify();
            Ok::<_, ControlError>(changed)
        })?;
        tracing::info!("display {id}: window access revoked by the agent (changed: {changed})");
        extra.insert("changed".into(), json!(changed));
        Ok(extra)
    }

    async fn give_back(&self, cx: &mut AsyncApp) -> Result<Map<String, Value>, ControlError> {
        let Self {
            core,
            id,
            window_id,
            all,
            ..
        } = *self;
        let mut extra = Map::new();
        let words = self.need_words()?;
        let wanted: Vec<u32> = match window_id {
            Some(w) if !all => vec![cast::id32(w)],
            None if all => core.read_with(cx, |c, _| {
                c.displays
                    .get(id)
                    .map(|d| d.handovers().iter().map(|t| t.window_id).collect())
                    .unwrap_or_default()
            }),
            _ => {
                return Err(ControlError::invalid(
                    "return needs windowId or all, one of them",
                ));
            }
        };
        if !crate::control::ui_bridge::ui_available() {
            return Err(ControlError::failed("no UI"));
        }
        let mut returned = Vec::new();
        let mut stuck = Vec::new();
        // One at a time, each after the input queued before it.
        for window in wanted {
            let given = core.update(cx, |c, cx| {
                let given = c.displays.return_handover(id, window);
                if given.is_ok() {
                    if let Some(access) = c.displays.access_mut(id) {
                        access.last = Some(Instruction {
                            action: ChatAction::Return,
                            text: words.clone(),
                        });
                    }
                    cx.notify();
                }
                given
            });
            let given = match given {
                Ok(given) => given,
                Err(e) if !all => return Err(ControlError::not_found(e)),
                Err(_) => continue,
            };
            let task = crate::control::ui_bridge::send_home(given.target, id, Some(given), cx)?;
            if !task.await {
                if !all {
                    return Err(ControlError::failed(format!(
                        "window {window} didn't leave your display, so it is still a Handover there. Tell the user; return can try again."
                    )));
                }
                stuck.push(window);
                continue;
            }
            tracing::info!(
                "display {id}: window {window} returned on the user's words as the agent relayed them: {words:?}"
            );
            returned.push(window);
        }
        extra.insert("returned".into(), json!(returned));
        if !stuck.is_empty() {
            extra.insert("stuck".into(), json!(stuck));
            // An older MCP passes this through beside its own note,
            // which says every window went back.
            extra.insert(
                "warning".into(),
                json!("The windows in stuck didn't leave your display and are still Handovers there. Tell the user; return can try again."),
            );
        }
        Ok(extra)
    }
}

#[cfg(test)]
mod resume_timeline_tests {
    use super::agent_resumed_note;
    use agent_screen_model::recording_playback::{Support, Timeline};

    #[test]
    fn agent_resumed_note_omits_reason_and_parses_in_timeline() {
        let note = agent_resumed_note("idle");
        let serialized = note.to_string();
        assert_eq!(
            note,
            serde_json::json!({ "action": "agentResumed", "signal": "idle" })
        );
        assert!(!serialized.contains("reason"));
        assert_eq!(Timeline::parse(Some(&serialized)).support, Support::Legacy);
    }
}
