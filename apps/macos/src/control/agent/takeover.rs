//! Coordinates Help Requests, Takeovers, and agent reports.

use super::Args;
use super::access::{LOOK_LIMIT, chat_control, look_at, resume_control};
use super::displays::lifetime::display;
use crate::control::server::ControlError;
use crate::core::Core;
use crate::model::{ControlAsk, EndReason, Wait};
use agent_screen_model::request::{Answer, HelpAsked, Kind, Resolution, Woken};
use agent_screen_model::takeover_end::{Hearing, Step};
use futures::FutureExt;
use gpui::{AsyncApp, Entity};
use serde_json::{Value, json};

/// What only the app knows for an agent's bug report (ADR 0024):
/// the setting, the macOS version, whether AeroSpace runs, the
/// titles of windows on the session's displays and their Display
/// Labels' task titles, which the report removes, and the display
/// log's lines about them.
pub(super) async fn report_context(
    core: &Entity<Core>,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let key = p.string("sessionKey").unwrap_or_default();
    let (ids, labels) = core.read_with(cx, |c, _| {
        let ids = c.displays.of_session(&key);
        let labels: Vec<String> = ids
            .iter()
            .filter_map(|&id| c.displays.get(id))
            .filter_map(|d| d.owner.as_ref().map(|o| o.title.clone()))
            .collect();
        (ids, labels)
    });
    let shell = crate::ui::shell::current().ok_or_else(|| ControlError::failed("no UI"))?;
    let (automatic, consent, aerospace) = shell
        .update(cx, |shell, _| {
            (
                shell.reports.automatic,
                shell.reports.consent,
                shell.aerospace_running(),
            )
        })
        .map_err(|e| ControlError::failed(e.to_string()))?;
    let (titles, log, (name, who)) = cx
        .background_executor()
        .spawn(async move {
            let titles: Vec<String> = ids
                .iter()
                .flat_map(|&id| crate::mac::windows::on_display(id))
                .map(|w| w.title)
                .filter(|t| !t.is_empty())
                .collect();
            (
                titles,
                crate::lifecycle::lines_about(&ids, 30),
                crate::reports::who(),
            )
        })
        .await;
    // The app's own build: what the user updates. The client's
    // process may be older.
    let build = agent_screen_mcp::diagnostics::build_identity(env!("CARGO_PKG_VERSION"));
    Ok(json!({
        "automatic": automatic,
        "consent": consent,
        "version": build.package_version,
        "revision": build.git_revision,
        "dirty": build.dirty,
        "macos": crate::reports::macos_version(),
        "aerospace": aerospace,
        "titles": titles,
        "private": labels.into_iter().chain(who).collect::<Vec<_>>(),
        "name": name,
        "log": log,
    }))
}

/// Queue a redacted bug report for the menu bar (ADR 0024). A relay may
/// submit immediately when the user has already agreed on the card.
pub(super) async fn file_report(p: &Args<'_>, cx: &mut AsyncApp) -> Result<Value, ControlError> {
    use agent_screen_model::report::{self as model, Filed, Via};
    let prefix = format!(
        "https://github.com/{}/issues/new?template={}&",
        model::REPO,
        model::TEMPLATE
    );
    let filing = model::Filing {
        agent: p.string("agent").unwrap_or_else(|| "An agent".into()),
        title: p
            .string("title")
            .ok_or_else(|| ControlError::invalid("title is required"))?,
        fingerprint: p.string("fingerprint").unwrap_or_default(),
        url: p
            .string("url")
            .filter(|u| u.starts_with(&prefix) && u.len() <= model::MAX_URL)
            .ok_or_else(|| ControlError::invalid(format!("url must start with {prefix}")))?,
        body: p
            .string("body")
            .unwrap_or_default()
            .chars()
            .take(20_000)
            .collect(),
    };
    let via = match p.string("via").as_deref() {
        Some("relay") => Via::Relay,
        _ => Via::Form,
    };
    let shell = crate::ui::shell::current().ok_or_else(|| ControlError::failed("no UI"))?;
    let filed = shell
        .update(cx, |shell, cx| shell.file_report(filing, via, cx))
        .map_err(|e| ControlError::failed(e.to_string()))?;
    Ok(match filed {
        Filed::Off => json!({ "status": "off" }),
        Filed::Send => json!({ "status": "send" }),
        Filed::Waiting(id) => json!({ "status": "waiting", "report": id }),
        Filed::Again(earlier) => json!({ "status": "again", "url": earlier.url }),
        Filed::TooMany => json!({ "status": "too_many" }),
    })
}

/// A Terminal-confirmed permission reset also asks in Settings unless
/// the e2e instance permits the socket reset directly.
pub(super) async fn reset_permissions(
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    use agent_screen_model::tcc_reset::{SocketReset, socket_reset};
    let confirmed = p.0.get("confirmed").and_then(Value::as_bool) == Some(true);
    let script = crate::mac::permissions::reset_script().map_err(ControlError::failed)?;
    let skip_settings = agent_screen_model::debug_gate::allow_socket_reset(
        cfg!(debug_assertions),
        agent_screen_mcp::endpoint::instance().as_deref(),
    );
    match socket_reset(confirmed, skip_settings) {
        SocketReset::Refuse => Err(ControlError::invalid(
            "resetPermissions needs the user's confirmation",
        )),
        SocketReset::Ask => {
            if let Some(shell) = crate::ui::shell::current() {
                let _ = shell.update(cx, |shell, cx| shell.ask_reset_in_settings(cx));
            }
            Ok(json!({ "status": "confirm" }))
        }
        SocketReset::Run => {
            let steps = script.steps.clone();
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(100))
                    .await;
                match crate::mac::permissions::spawn_reset_and_clear(&script) {
                    Ok(()) => cx.update(|cx| cx.quit()),
                    Err(error) => log::warn!("reset permissions: {error}"),
                }
            })
            .detach();
            Ok(json!({ "status": "resetting", "pid": std::process::id(), "steps": steps }))
        }
    }
}

pub(super) fn agent_ready(p: &Args<'_>, cx: &mut AsyncApp) -> Result<Value, ControlError> {
    // Stored and logged in English; `shell::shown_client` says it
    // in the UI's language.
    let client = p
        .string("client")
        .unwrap_or_else(|| crate::ui::shell::UNNAMED_CLIENT.into());
    if let Some(shell) = crate::ui::shell::current() {
        let _ = shell.update(cx, |shell, cx| shell.agent_ready(client, cx));
    }
    Ok(json!({}))
}

pub(super) async fn request_help(
    core: &Entity<Core>,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let id = display(core, p, true, cx)?;
    let reason = p
        .string("reason")
        .filter(|r| !r.is_empty())
        .ok_or_else(|| ControlError::invalid("reason is required"))?;
    let steps = match p.0.get("steps") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|v| {
                v.as_str()
                    .map(String::from)
                    .ok_or_else(|| ControlError::invalid("steps are strings"))
            })
            .collect::<Result<_, _>>()?,
        Some(_) => return Err(ControlError::invalid("steps is a list of strings")),
    };
    let steps = agent_screen_model::model::help_steps(steps).map_err(ControlError::invalid)?;
    // The asker's MCP server understands answers other than a
    // Takeover (ADR 0015). One built earlier doesn't say so.
    let answers = p.flag("answers");
    let asked = core.update(cx, |c, cx| {
        let asked = c.displays.request_help(id, reason, steps, answers);
        cx.notify();
        asked
    });
    Ok(match asked {
        Some(HelpAsked::Answered(woken)) => json!({ "answered": woken.to_json(false) }),
        Some(HelpAsked::Opened(request)) => json!({ "requestId": request }),
        None => json!({ "requestId": null }),
    })
}

pub(super) fn withdraw_help(
    core: &Entity<Core>,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let id = display(core, p, false, cx)?;
    let withdrawn = core.update(cx, |c, cx| {
        let withdrawn = c.displays.withdraw_help(id);
        if withdrawn {
            cx.notify();
        }
        withdrawn
    });
    Ok(json!({ "withdrawn": withdrawn }))
}

/// The agent relays the user's answer from the conversation. The Help
/// Request ends as Continue, just as it does from the Help Card.
pub(super) fn answer_help(
    core: &Entity<Core>,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let id = display(core, p, true, cx)?;
    let words = p
        .string("userInstruction")
        .filter(|w| !w.trim().is_empty())
        .ok_or_else(|| ControlError::invalid("userInstruction is required"))?;
    core.update(cx, |c, cx| {
        c.answer(id, Kind::Help, None, Answer::Continue, cx)
            .map_err(|why| ControlError::failed(why.message()))?;
        // The agent relayed it: its next wait needn't hear it.
        c.displays.forget_unheard(id);
        log::info!("display {id}: Help Request answered in the conversation");
        crate::mac::recording::note(
            id,
            json!({ "action": "helpAnswered", "by": "chat", "instruction": words }),
        );
        Ok::<_, ControlError>(())
    })?;
    Ok(json!({ "answered": true }))
}

/// During a Takeover, ask the user to hand the display back.
pub(super) fn request_control(
    core: &Entity<Core>,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    if let Some(words) = p.string("userInstruction") {
        let id = display(core, p, true, cx)?;
        return chat_control(core, id, &words, p.string("control").as_deref(), cx);
    }
    let id = display(core, p, false, cx)?;
    // The agent saw its step done after a Done Signal and ends the
    // Takeover itself (ADR 0027). Refused, it says why and asks
    // the user nothing.
    if let Some(why) = p.string("resume").filter(|r| !r.trim().is_empty()) {
        let signal = p
            .int("signalId")
            .and_then(|n| u64::try_from(n).ok())
            .ok_or_else(|| ControlError::invalid("signalId is required with resume"))?;
        return resume_control(core, id, signal, why, cx);
    }
    let reason = p
        .string("reason")
        .filter(|r| !r.is_empty())
        .ok_or_else(|| ControlError::invalid("reason is required"))?;
    let asked = core.update(cx, |c, cx| {
        let asked = c.displays.request_control(id, reason);
        if asked == ControlAsk::Asked {
            cx.notify();
        }
        asked
    });
    Ok(json!({
        "requested": asked != ControlAsk::NotNeeded,
        "alreadyAsked": asked == ControlAsk::AlreadyAsked,
    }))
}

pub(super) fn withdraw_control_request(
    core: &Entity<Core>,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let id = display(core, p, false, cx)?;
    let withdrawn = core.update(cx, |c, cx| {
        let withdrawn = c.displays.withdraw_control_request(id);
        if withdrawn {
            cx.notify();
        }
        withdrawn
    });
    Ok(json!({ "withdrawn": withdrawn }))
}

pub(super) async fn wait_for_control(
    core: &Entity<Core>,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let id = display(core, p, false, cx)?;
    // The MCP server tells the agent when the user may be done
    // with a Takeover (ADR 0027). One built earlier doesn't know
    // that answer, and hears only the hand-back.
    let hearing = Hearing::new(
        std::time::Instant::now(),
        p.number("timeoutSeconds"),
        p.flag("doneSignals"),
    );
    let wait = core.update(cx, |c, _| c.displays.wait_for_control(id));
    // What still waits for the user, when the wait ends unanswered.
    let unanswered = |cx: &mut AsyncApp| {
        let open = core.read_with(cx, |c, _| c.displays.waiting_on(id));
        Woken::of(open, Resolution::TimedOut)
    };
    let mut done = None;
    let woken = match wait {
        Wait::Now(woken) => woken,
        // The model says what the wait does next (`wait_step`):
        // sleep, look at a Done Signal, or stop at its deadline.
        // The waiter stays in place all along, so an answer given
        // while it looks, a hand-back or a Keep, is the answer.
        Wait::Later(rx) => {
            let mut rx = rx.fuse();
            let answered =
                |woken: Result<Woken, _>| woken.unwrap_or(Woken::of(None, Resolution::Ended));
            loop {
                let step = core.read_with(cx, |c, _| {
                    c.displays
                        .wait_step(id, &hearing, std::time::Instant::now())
                });
                match step {
                    Step::TimedOut => break unanswered(cx),
                    Step::Sleep(span) => {
                        let sleep = FutureExt::fuse(cx.background_executor().timer(span));
                        futures::pin_mut!(sleep);
                        futures::select_biased! {
                            woken = rx => break answered(woken),
                            _ = sleep => {}
                        }
                    }
                    Step::Look(found) => {
                        let look = FutureExt::fuse(look_at(core, id, cx));
                        let limit = FutureExt::fuse(cx.background_executor().timer(LOOK_LIMIT));
                        futures::pin_mut!(look, limit);
                        // A look that fails or takes too long
                        // still leaves the news.
                        let shot = futures::select_biased! {
                            woken = rx => break answered(woken),
                            shot = look => shot,
                            _ = limit => None,
                        };
                        // Told only if it still stands: the user
                        // may have come back meanwhile.
                        let heard = core.update(cx, |c, _| {
                            c.displays
                                .hear_done_signal(id, found.id, std::time::Instant::now())
                        });
                        if let Some(signal) = heard {
                            log::info!(
                                "display {id}: a wait for control hears Done Signal {}: {}",
                                signal.id,
                                signal.signal.tag()
                            );
                            done = Some((signal, shot));
                            break unanswered(cx);
                        }
                        log::info!(
                            "display {id}: Done Signal {} was withdrawn while the wait looked",
                            found.id
                        );
                    }
                }
            }
        }
    };
    // Ended because the user closed it: the agent should stop.
    let ended = (woken.resolution == Resolution::Ended)
        .then(|| core.read_with(cx, |c, _| c.displays.ended_reason(id)))
        .flatten();
    let closed = ended == Some(EndReason::ClosedByUser);
    // An MCP server built before resolutions reads these flags.
    let (help_open, control_asked) = core.read_with(cx, |c, _| {
        c.displays.get(id).map_or((false, false), |d| {
            (
                d.requests.is_open(Kind::Help) && !d.takeover,
                d.requests.agent_asked_control(),
            )
        })
    });
    // How long the user has left the mouse and keyboard alone while
    // they hold the display: done, they may only have missed the
    // hand-back, as after a passkey that ended in seconds.
    let idle = core
        .read_with(cx, |c, _| c.displays.get(id).is_some_and(|d| d.takeover))
        .then(|| crate::mac::ime::user_idle().floor() as u64);
    let mut out = woken.to_json(closed);
    if let Some(reason) = ended {
        let kind = core.read_with(cx, |c, _| {
            c.displays
                .get(id)
                .map(|d| d.kind)
                .or_else(|| c.displays.endings.get(id).map(|e| e.kind))
                .unwrap_or(crate::model::DisplayKind::Virtual)
        });
        out["endedReason"] = json!(reason.tag());
        out["endedMessage"] = json!(agent_screen_model::ended::ended_message(
            id, kind, reason, true
        ));
    }
    out["helpOpen"] = json!(help_open);
    out["controlAsked"] = json!(control_asked);
    out["userIdleSeconds"] = json!(idle);
    if let Some((done, shot)) = done {
        out["resolution"] = json!("userMayBeDone");
        out["signal"] = json!(done.signal.tag());
        out["signalId"] = json!(done.id);
        out["signalReason"] = json!(done.signal.reason());
        // The display as the wait saw it, for the agent to check
        // its step.
        if let Some(shot) = shot {
            out["screenshot"] = shot;
        }
    }
    Ok(out)
}
