//! Keyboard actions and App Turns for input.

use super::super::Args;
use super::super::displays::lifetime::input_display;
use super::super::user_display::{
    DisplayBinding, direct_keyboard_target_pid, display_binding, live_user_display_guard,
    queued_direct_input,
};
use super::keyboard_borrow::through_input_method;
use super::{Arm, stopped_input};
use crate::control::server::ControlError;
use crate::control::server::cast;
use crate::control::shared_app::Beside;
use crate::control::{off, shared_app};
use crate::core::Core;
use crate::keychord::KeyChord;
use crate::mac::input::Sent;
use crate::mac::{app, ax, cg, windows};
use crate::model::{DisplayId, Rect};
use agent_screen_model::app_turn::What;
use agent_screen_model::key_window::PostGate;
use agent_screen_model::shared_app::Front;
use gpui::{AsyncApp, Entity};
use serde_json::json;
use std::time::Duration;

pub(in crate::control::agent) async fn type_action(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Arm, ControlError> {
    let id = input_display(core, p, cx).await?;
    let super::super::wire::TypeParams {
        text,
        via_input_method,
        input_source,
    } = super::super::wire::type_params(p)?;
    let binding = display_binding(core, id, cx);
    if binding.kind == crate::model::DisplayKind::User {
        live_user_display_guard(core, &binding, cx)?;
        agent_screen_model::direct_input::reject_ime_flags(
            via_input_method,
            input_source.as_deref(),
        )
        .map_err(ControlError::invalid)?;
        let target_pid = direct_keyboard_target_pid(cx).await?;
        let op = agent_screen_model::direct_input::type_operation_token(id, &text);
        let reason = agent_screen_model::direct_input::type_reason(&text);
        return Ok(Arm::Early(
            queued_direct_input(
                core,
                connection,
                &binding,
                p,
                op,
                reason,
                target_pid,
                agent_screen_model::input_queue::DirectAction::Type { text },
                cx,
            )
            .await,
        ));
    }
    if via_input_method {
        let keys = crate::keychord::keys_for_text(&text).map_err(|c| {
            ControlError::invalid(format!(
                "{c:?} has no key on a US keyboard. Through the input method, type the keys it composes from, such as pinyin letters."
            ))
        })?;
        return Ok(Arm::Early(
            through_input_method(core, id, keys, input_source, cx).await,
        ));
    }
    type_on_agent_display(core, id, &text, cx).await
}

async fn type_on_agent_display(
    core: &Entity<Core>,
    id: DisplayId,
    text: &str,
    cx: &mut AsyncApp,
) -> Result<Arm, ControlError> {
    let forwarder = core.update(cx, |c, _| c.forwarder(id));
    let bounds = cg::display_bounds(id);
    let chars: Vec<char> = crate::mac::input::typed_text(text).chars().collect();
    let total = chars.len();
    let partial = |done: usize, e: ControlError| typed_partly(done, total, e);
    let _turn = keys_turn(core, id, &forwarder, bounds, cx).await?;
    let typed = async {
        let mut done = 0;
        let mut zero_fronts = 0u8;
        // In runs of 20, about 100 ms each, so the user switching to
        // the app mid-way stops the rest; the app coming to the
        // front stops a run at the next key.
        while done < total {
            let gate = keys_gate(core, id, &forwarder, bounds, KeyGateMode::Stream, cx)
                .await
                .map_err(|e| partial(done, e))?;
            let post_gate = match gate {
                Gate::Post(post_gate) => post_gate,
                Gate::Beside(beside) => {
                    let rest: String = chars[done..].iter().collect();
                    return shared_app::type_text(id, beside, &rest, done, &forwarder, cx)
                        .await
                        .map_err(|e| if done > 0 { e.with_sent(true) } else { e });
                }
            };
            let run: String = chars[done..].iter().take(20).collect();
            let length = run.chars().count();
            match forwarder.type_text(run, bounds, post_gate).await {
                Sent::Nowhere => {
                    if forwarder.agent_stopped() {
                        return Err(partial(done, stopped_input(id, "the text", false)));
                    }
                    return Err(partial(done, keys_refused(core, &forwarder, id, cx).await));
                }
                Sent::Dropped(shown) => {
                    let typed = done + length;
                    let shown: String = shown.chars().take(300).collect();
                    return Err(ControlError::failed(format!(
                        "sent {typed} of {total} characters, but the field holds {shown:?}, without some of them: the app dropped keys that came too fast, or changed the text. Typing stopped there. Select the field's text and type it again in shorter calls, a word or a few characters each, then check the field."
                    ))
                    .with_sent(true));
                }
                Sent::Unverified => {
                    let typed = done + length;
                    return Err(ControlError::failed(format!(
                        "sent {typed} of {total} characters, then the field stopped answering accessibility before the text could be read back. Typing stopped there. Take a screenshot before you type the rest."
                    ))
                    .with_sent(true));
                }
                Sent::Typed(typed) => {
                    let typed = done + typed;
                    return Err(ControlError::takeover(format!(
                        "the user took over display {id} after {typed} of {total} characters. Call wait_for_control, then take a screenshot before you type the rest."
                    ))
                    .with_sent(typed > 0));
                }
                Sent::Fronted(0) => {
                    zero_fronts += 1;
                    if zero_fronts >= 3 {
                        return Err(partial(
                            done,
                            ControlError::failed(
                                "the target app kept coming to the front before typing could start. Nothing was sent. Retry once focus settles.",
                            ),
                        ));
                    }
                }
                Sent::Fronted(typed) => {
                    zero_fronts = 0;
                    done += typed;
                }
                Sent::All | Sent::Stopped(_) => {
                    zero_fronts = 0;
                    done += length;
                }
            }
        }
        // Return and Tab move on from what the last click picked.
        if chars.iter().any(|c| matches!(c, '\n' | '\r' | '\t')) {
            shared_app::forget(id);
        }
        Ok(json!({}))
    }
    .await;
    forwarder.keys_done().await;
    Ok(Arm::Finish(typed))
}

/// `e` stopped the text after `done` of its `total` characters went out.
fn typed_partly(done: usize, total: usize, e: ControlError) -> ControlError {
    match done {
        0 => e.before_input(),
        _ => ControlError::failed(format!(
            "typed {done} of {total} characters, then stopped: {} If you retry, type only the rest, or replace the whole field with set_value.",
            e.message
                .replace("Nothing was sent.", "Nothing more was sent.")
        ))
        .with_sent(true),
    }
}

pub(in crate::control::agent) async fn key_action(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Arm, ControlError> {
    let id = input_display(core, p, cx).await?;
    let params = super::super::wire::key_params(p)?;
    let binding = display_binding(core, id, cx);
    if binding.kind == crate::model::DisplayKind::User {
        return queue_user_keys(core, connection, &binding, p, params, cx).await;
    }
    let super::super::wire::KeyParams {
        keys,
        chords,
        via_input_method,
        input_source,
        repeat,
    } = params;
    if via_input_method {
        return Ok(Arm::Early(
            through_input_method(core, id, chords, input_source, cx).await,
        ));
    }
    let forwarder = core.update(cx, |c, _| c.forwarder(id));
    let bounds = cg::display_bounds(id);
    let names: Vec<&str> = keys.split_whitespace().collect();
    let run = KeyRun {
        core,
        id,
        forwarder: &forwarder,
        bounds,
        total: chords.len(),
    };
    let _turn = keys_turn(core, id, &forwarder, bounds, cx).await?;
    let pressed = async {
        let mut notes = Vec::new();
        // Whether anything changed after the last key that pressed.
        let mut changed = None;
        for (pressed, chord) in chords.into_iter().enumerate() {
            let name = names.get(pressed).copied().unwrap_or("key");
            let after = run
                .press(pressed, chord, name, repeat, &mut notes, cx)
                .await?;
            changed = after.or(changed);
        }
        Ok(if notes.is_empty() {
            json!({})
        } else {
            let mut reply = json!({ "route": "accessibility", "note": notes.join(" ") });
            if let Some(changed) = changed {
                reply["changed"] = json!(changed);
            }
            reply
        })
    }
    .await;
    forwarder.keys_done().await;
    Ok(Arm::Finish(pressed))
}

async fn queue_user_keys(
    core: &Entity<Core>,
    connection: u64,
    binding: &DisplayBinding,
    p: &Args<'_>,
    params: super::super::wire::KeyParams,
    cx: &mut AsyncApp,
) -> Result<Arm, ControlError> {
    let super::super::wire::KeyParams {
        keys,
        chords,
        via_input_method,
        input_source,
        repeat,
    } = params;
    let id = binding.id;
    live_user_display_guard(core, binding, cx)?;
    agent_screen_model::direct_input::reject_ime_flags(via_input_method, input_source.as_deref())
        .map_err(ControlError::invalid)?;
    let repeat = cast::count(repeat.clamp(1, 50));
    let mut expanded = Vec::with_capacity(chords.len() * repeat);
    for chord in &chords {
        for _ in 0..repeat {
            expanded.push(*chord);
        }
    }
    let target_pid = direct_keyboard_target_pid(cx).await?;
    Ok(Arm::Early(
        queued_direct_input(
            core,
            connection,
            binding,
            p,
            format!("direct-key:{id}:{keys}:{repeat}"),
            format!("Press {keys} on the user's screen"),
            target_pid,
            agent_screen_model::input_queue::DirectAction::Key {
                chords: expanded,
                label: keys,
            },
            cx,
        )
        .await,
    ))
}

struct KeyRun<'a> {
    core: &'a Entity<Core>,
    id: DisplayId,
    forwarder: &'a crate::mac::input::Forwarder,
    bounds: Rect,
    total: usize,
}

impl KeyRun<'_> {
    fn partial(&self, pressed: usize, e: ControlError) -> ControlError {
        match pressed {
            0 => e,
            _ => ControlError::failed(format!(
                "pressed {pressed} of {} keys, then stopped: {} If you retry, press only the rest.",
                self.total,
                e.message
                    .replace("Nothing was sent.", "Nothing more was sent.")
            ))
            .with_sent(true),
        }
    }

    async fn press(
        &self,
        pressed: usize,
        chord: KeyChord,
        name: &str,
        repeat: i64,
        notes: &mut Vec<String>,
        cx: &mut AsyncApp,
    ) -> Result<Option<bool>, ControlError> {
        let (core, id, forwarder, bounds) = (self.core, self.id, self.forwarder, self.bounds);
        let partial = |e| self.partial(pressed, e);
        if forwarder.agent_stopped() {
            return Err(ControlError::takeover(format!(
                "the user took over display {id} after {pressed} of {} keys. Call wait_for_control, then take a screenshot before you press the rest.",
                self.total
            ))
            .with_sent(pressed > 0));
        }
        let gate_mode = if repeat > 1 {
            KeyGateMode::Stream
        } else {
            KeyGateMode::DiscreteKey
        };
        for attempt in 0..2 {
            let gate = keys_gate(core, id, forwarder, bounds, gate_mode, cx)
                .await
                .map_err(|e| partial(e.before_input()))?;
            let post_gate = match gate {
                Gate::Post(post_gate) => post_gate,
                Gate::Beside(beside) => {
                    if repeat > 1 {
                        return Err(partial(shared_app::refusal(
                            beside,
                            &format!("{name} with repeat"),
                        )));
                    }
                    let (note, after) = shared_app::key(id, beside, chord, name, forwarder, cx)
                        .await
                        .map_err(partial)?;
                    notes.push(note);
                    return Ok(after);
                }
            };
            // Select All needs a first responder, which an app in the
            // background lacks; set the selection through accessibility.
            if chord == KeyChord::parse("cmd+a").expect("a chord")
                && self.select_all(cx).await.map_err(partial)?
            {
                return Ok(None);
            }
            let sent = forwarder.press(chord, repeat, bounds, post_gate).await;
            // A posted key may move focus on from what the last
            // click picked, as Tab does.
            if sent.is_some_and(|n| n > 0) {
                shared_app::forget(id);
            }
            if forwarder.agent_stopped() && sent.is_none_or(|n| n < repeat.max(1)) {
                let some = sent.is_some_and(|n| n > 0);
                return Err(partial(stopped_input(id, "the keys", some)));
            }
            // Host came to the front between gating and key 0: re-gate cleanly
            // before sending anything so stream/Accessibility rules apply (#696).
            if sent == Some(0) && attempt == 0 {
                continue;
            }
            return match sent {
                None => Err(partial(
                    keys_refused(core, forwarder, id, cx).await.before_input(),
                )),
                // The app came to the front partway through.
                Some(sent) if sent < repeat.max(1) => {
                    let why = match keys_gate(core, id, forwarder, bounds, KeyGateMode::Stream, cx)
                        .await
                    {
                        Ok(Gate::Beside(beside)) => shared_app::refusal(beside, "the rest").message,
                        Err(e) => e.message,
                        Ok(Gate::Post(_)) => "its app came to the front.".into(),
                    };
                    Err(partial(
                        ControlError::failed(format!(
                            "{name} went out {sent} of {repeat} times, then stopped: {why}"
                        ))
                        .with_sent(sent > 0),
                    ))
                }
                Some(_) => Ok(None),
            };
        }
        unreachable!("press loop always returns on attempt 1")
    }

    async fn select_all(&self, cx: &mut AsyncApp) -> Result<bool, ControlError> {
        let (id, forwarder) = (self.id, self.forwarder);
        if forwarder.agent_stopped() {
            return Err(stopped_input(id, "the keys", false));
        }
        if let Some(target) = forwarder.keys_target(self.bounds).await {
            if forwarder.agent_stopped() {
                return Err(stopped_input(id, "the keys", false));
            }
            let stop_check = forwarder.clone();
            let selected = cx
                .background_executor()
                .spawn(async move { ax::select_all(target, move || stop_check.agent_stopped()) })
                .await;
            if selected {
                return Ok(true);
            }
        }
        if forwarder.agent_stopped() {
            return Err(stopped_input(id, "the keys", false));
        }
        Ok(false)
    }
}

/// Whether the caller is sending a single discrete key chord (`repeat <= 1`)
/// or a multi-key stream (`type`, repeated keys, held key, input method).
///
/// When another window on the same Agent Display has focus (`#162` / `#696`,
/// e.g. a Go-to-Folder sub-sheet) while the app also has a user window, a
/// single discrete key posts directly to the Agent Display; a multi-key stream
/// stays on the Accessibility route so a mid-stream focus change cannot leak
/// characters into the user's window.
#[derive(Clone, Copy, PartialEq, Eq)]
enum KeyGateMode {
    DiscreteKey,
    Stream,
}

/// Where an agent's keys go: posted to the app, or, when it is the user's
/// front app with their window focused, beside that window (#110).
enum Gate {
    Post(PostGate),
    Beside(Beside),
}

async fn keys_gate(
    core: &Entity<Core>,
    id: DisplayId,
    forwarder: &crate::mac::input::Forwarder,
    within: Rect,
    mode: KeyGateMode,
    cx: &mut AsyncApp,
) -> Result<Gate, ControlError> {
    if forwarder.agent_stopped() {
        return Err(stopped_input(id, "the keys", false));
    }
    let Some((target, host)) = forwarder.keys_focus(within).await else {
        if forwarder.agent_stopped() {
            return Err(stopped_input(id, "the keys", false));
        }
        return Err(keys_refused(core, forwarder, id, cx).await);
    };
    if forwarder.agent_stopped() {
        return Err(stopped_input(id, "the keys", false));
    }
    let front = shared_app::front_for_host(target, host, cx).await;
    if forwarder.agent_stopped() {
        return Err(stopped_input(id, "the keys", false));
    }
    match front {
        (Front::No, _) => Ok(Gate::Post(PostGate::Background)),
        // In front with the agent's window focused, as when an app it
        // started activates itself, keys go to that window: fine.
        (Front::TargetFocused, _) => Ok(Gate::Post(PostGate::FrontStream)),
        // Another window or sheet on the same Agent Display has focus (#696):
        // a discrete key posts cleanly; a multi-key stream preserves #162's
        // Accessibility insert path without mislabeling it as the user's window.
        (Front::AgentDisplayFocused, _) if mode == KeyGateMode::DiscreteKey => {
            Ok(Gate::Post(PostGate::FrontDiscrete))
        }
        (Front::AgentDisplayFocused, Some(focused)) => Ok(Gate::Beside(
            Beside::agent_display(target, focused).with_host(host),
        )),
        (Front::OtherFocused, Some(focused)) => Ok(Gate::Beside(
            Beside::users_window(target, focused).with_host(host),
        )),
        _ => {
            let name = windows::find(host.window_id)
                .or_else(|| windows::find(target.window_id))
                .map_or_else(|| "that app".into(), |w| w.app);
            Err(shared_app::unknown_focus(host, &name))
        }
    }
}

/// Keys that go out only as posted events, as a held key or the input
/// method's: refused beside the user's window.
pub(in crate::control::agent) async fn keys_allowed(
    core: &Entity<Core>,
    id: DisplayId,
    forwarder: &crate::mac::input::Forwarder,
    within: Rect,
    cx: &mut AsyncApp,
) -> Result<PostGate, ControlError> {
    match keys_gate(core, id, forwarder, within, KeyGateMode::Stream, cx).await? {
        Gate::Post(post_gate) => Ok(post_gate),
        Gate::Beside(beside) => Err(shared_app::refusal(beside, "the keys")),
    }
}

pub(in crate::control::agent) fn forwarder_stopped(
    core: &Entity<Core>,
    id: DisplayId,
    cx: &mut AsyncApp,
) -> bool {
    core.update(cx, |c, _| c.forwarder(id)).agent_stopped()
}

async fn keys_refused_known(
    core: &Entity<Core>,
    forwarder: &crate::mac::input::Forwarder,
    id: DisplayId,
    cx: &mut AsyncApp,
) -> Option<ControlError> {
    if let Some(busy) = app_busy(core, forwarder, cx).await {
        return Some(busy);
    }
    if let Some(lost) = forwarder.take_lost().await {
        use agent_screen_model::key_window::Loss;
        let w = lost.window;
        let title = if w.title.is_empty() {
            String::new()
        } else {
            format!(" {:?}", w.title)
        };
        let (why, next) = match lost.reason {
            Loss::Left => (
                format!("moved off display {id}"),
                "or call place_window to bring the window back",
            ),
            Loss::Closed => ("closed".into(), "or launch it again"),
        };
        let mut error = ControlError::not_found(format!(
            "{} window{title} {why}. Nothing was sent. Click a window on display {id} {next}.",
            w.app
        ));
        if lost.reason == Loss::Left
            && let Some(turn) = core.read_with(cx, |c, _| {
                let now = c.elapsed_ms();
                let held = c.displays.held_by_at(
                    id,
                    w.host,
                    windows::recorded_owner(w.host.window_id),
                    now,
                )?;
                c.displays.turn_entry(&held, w.host.window_id, &w.app, now)
            })
        {
            crate::control::turn::put_on_error(&mut error, &[turn]);
        }
        return Some(error);
    }
    forwarder
        .take_refused()
        .await
        .map(|refused| refused_error(&refused, id))
}

/// Why keys found nowhere to go: another display's App Turn kept them out
/// (ADR 0030), their app's focused window was off the Agent Displays, so
/// they were refused (#120), or no window on the display takes keys.
pub(super) async fn keys_refused(
    core: &Entity<Core>,
    forwarder: &crate::mac::input::Forwarder,
    id: DisplayId,
    cx: &mut AsyncApp,
) -> ControlError {
    match keys_refused_known(core, forwarder, id, cx).await {
        Some(error) => error,
        None => no_keyboard_target(),
    }
}

/// The `app_busy` refusal for input another display's App Turn kept out
/// (ADR 0030), naming that display's session.
pub(super) fn busy_error(c: &Core, busy: crate::mac::app_turn::Busy) -> ControlError {
    use crate::mac::app_turn::Busy;
    use agent_screen_model::app_turn::{busy_text, key_window_text};
    let label = |display: DisplayId| {
        c.displays.get(display).map_or_else(
            || "another Agent Display".to_string(),
            agent_screen_model::model::Display::label,
        )
    };
    let app = |pid: i32| app::name(pid).unwrap_or_else(|| "the app".into());
    ControlError::app_busy(match busy {
        Busy::Turn { pid, holder, secs } => {
            busy_text(&label(holder.display), &app(pid), holder.what, secs)
        }
        Busy::KeyWindow { pid, holder } => key_window_text(&label(holder), &app(pid)),
    })
}

/// After a call that sent nothing: the `app_busy` refusal, when another
/// display's App Turn kept it out.
pub(in crate::control::agent) async fn app_busy(
    core: &Entity<Core>,
    forwarder: &crate::mac::input::Forwarder,
    cx: &mut AsyncApp,
) -> Option<ControlError> {
    let busy = forwarder.take_busy()?;
    Some(core.read_with(cx, |c, _| busy_error(c, busy)))
}

/// Display `id`'s App Turn at `pid` for one call (ADR 0030): waits for
/// another display's, then fails with `app_busy` and nothing sent.
pub(in crate::control::agent) async fn app_turn(
    core: &Entity<Core>,
    id: DisplayId,
    pid: i32,
    what: What,
    cx: &mut AsyncApp,
) -> Result<crate::mac::app_turn::Held, ControlError> {
    match off(cx, move || crate::mac::app_turn::hold(pid, id, what)).await {
        Ok(held) => Ok(held),
        Err(busy) => Err(core.read_with(cx, |c, _| busy_error(c, busy))),
    }
}

/// Display `id`'s App Turn at the app keys go to, for a whole `type` or
/// `key` call with its read-backs: its runs of keys share it.
async fn keys_turn(
    core: &Entity<Core>,
    id: DisplayId,
    forwarder: &crate::mac::input::Forwarder,
    bounds: Rect,
    cx: &mut AsyncApp,
) -> Result<Option<crate::mac::app_turn::Held>, ControlError> {
    let Some(pid) = forwarder.keys_app(bounds).await else {
        return Ok(None);
    };
    app_turn(core, id, pid, What::Keys, cx).await.map(Some)
}

pub(in crate::control::agent) fn refused_error(
    refused: &crate::mac::input::Refused,
    id: DisplayId,
) -> ControlError {
    use agent_screen_model::key_window::RefusedWindow;
    let app = &refused.app;
    let focused = match &refused.window {
        RefusedWindow::Named(title) => {
            format!("{app}'s focused window, {title:?}, is not on an Agent Display")
        }
        RefusedWindow::Untitled(_) => {
            format!("{app}'s focused window is untitled and not on an Agent Display")
        }
        RefusedWindow::Unlisted(wid) => format!(
            "{app}'s focused window (window {wid}) could not be verified on an Agent Display"
        ),
        RefusedWindow::Unknown => format!(
            "Accessibility could not say which window of {app} has focus, and {app} has a window that is not on an Agent Display"
        ),
    };
    ControlError::failed(format!(
        "{focused}, so keys posted to {app} could reach the user's window instead of yours on display {id}. Agent Screen refused the keys before sending any, and won't bring {app} to the front to fix that. Use act_on_element insert_text or set_value on the field, or click inside your window once and retry."
    ))
}

pub(in crate::control::agent) fn no_keyboard_target() -> ControlError {
    ControlError::not_found(
        "no window on the display can take keyboard input; launch an app or click a field first",
    )
}

pub(in crate::control::agent) async fn hold_key(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Arm, ControlError> {
    let id = input_display(core, p, cx).await?;
    let super::super::wire::HoldKeyParams {
        keys,
        chord,
        seconds,
    } = super::super::wire::hold_key_params(p)?;
    let binding = display_binding(core, id, cx);
    if binding.kind == crate::model::DisplayKind::User {
        live_user_display_guard(core, &binding, cx)?;
        if !seconds.is_finite() || seconds <= 0.0 {
            return Err(ControlError::invalid(
                "duration must be between 1 ms and 10000 ms",
            ));
        }
        let raw_ms = cast::secs_to_ms(seconds);
        let duration_ms = agent_screen_model::direct_input::validate_hold_duration_ms(raw_ms)
            .map_err(ControlError::invalid)?;
        let target_pid = direct_keyboard_target_pid(cx).await?;
        return Ok(Arm::Early(
            queued_direct_input(
                core,
                connection,
                &binding,
                p,
                format!("direct-hold-key:{id}:{keys}:{duration_ms}"),
                format!("Hold {keys} for {duration_ms} ms on the user's screen"),
                target_pid,
                agent_screen_model::input_queue::DirectAction::HoldKey {
                    chord,
                    duration_ms,
                    label: keys,
                },
                cx,
            )
            .await,
        ));
    }
    let held = Duration::from_secs_f64(seconds.clamp(0.05, 10.0));
    let forwarder = core.update(cx, |c, _| c.forwarder(id));
    let within = cg::display_bounds(id);
    // The app's turn from the press to the release (ADR 0030).
    let _turn = keys_turn(core, id, &forwarder, within, cx).await?;
    let mut pressed = None;
    for attempt in 0..2 {
        let post_gate = match keys_allowed(core, id, &forwarder, within, cx).await {
            Ok(post_gate) => post_gate,
            Err(e) => {
                forwarder.keys_done().await;
                return Err(e);
            }
        };
        if let Some(target) = forwarder.chord(chord, true, within, post_gate).await {
            pressed = Some(target);
            break;
        }
        let e = if forwarder.agent_stopped() {
            Some(stopped_input(id, "the held keys", false))
        } else if let Some(known) = keys_refused_known(core, &forwarder, id, cx).await {
            Some(known)
        } else if attempt == 0 {
            None
        } else {
            Some(match keys_allowed(core, id, &forwarder, within, cx).await {
                Err(e) => e,
                Ok(_) => ControlError::failed(
                    "the target app kept coming to the front before the held keys could start. Nothing was sent. Retry once focus settles.",
                ),
            })
        };
        if let Some(e) = e {
            forwarder.keys_done().await;
            return Err(e);
        }
    }
    let Some(pressed) = pressed else {
        forwarder.keys_done().await;
        return Err(no_keyboard_target());
    };
    // Let go at once if the user takes over: their keys would come
    // out with the agent's modifier held.
    let until = std::time::Instant::now() + held;
    while std::time::Instant::now() < until && !forwarder.agent_stopped() {
        cx.background_executor()
            .timer(Duration::from_millis(50).min(until - std::time::Instant::now()))
            .await;
    }
    // Released where it was pressed, wherever keys go now.
    forwarder.release_chord(chord, pressed).await;
    forwarder.keys_done().await;
    if forwarder.agent_stopped() {
        return Err(ControlError::takeover(format!(
            "the user took over display {id}, so the keys were released early. Call wait_for_control to wait until they hand it back."
        )));
    }
    Ok(Arm::Finish(Ok(json!({}))))
}

#[test]
fn text_that_stops_partway_says_that_some_went_out() {
    let stop = || ControlError::not_found("no window there");
    assert_eq!(typed_partly(0, 5, stop()).sent, Some(false));
    assert_eq!(typed_partly(3, 5, stop()).sent, Some(true));
    let some_went_out = typed_partly(0, 5, stop().with_sent(true));
    assert_eq!(some_went_out.sent, Some(true));
}
