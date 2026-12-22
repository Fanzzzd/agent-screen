//! Coordinates Help Requests, Takeovers, and agent reports.

use super::Args;
use super::access::{chat_control, look_at, resume_control};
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
    let key = super::wire::report_context_session_key(p);
    let (ids, labels) = core.read_with(cx, |c, _| {
        let ids = c.displays.of_session(&key);
        let labels: Vec<String> = ids
            .iter()
            .filter_map(|&id| c.displays.get(id))
            .filter_map(|d| d.owner.as_ref().map(|o| o.title.clone()))
            .collect();
        (ids, labels)
    });
    let crate::control::ui_bridge::ReportContextSnapshot {
        automatic,
        consent,
        aerospace,
    } = crate::control::ui_bridge::report_context(cx)?;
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
    use agent_screen_model::report::Filed;
    let (filing, via) = super::wire::file_report_params(p)?;
    let filed = crate::control::ui_bridge::file_report(filing, via, cx)?;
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
    let confirmed = super::wire::reset_permissions_confirmed(p);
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
            crate::control::ui_bridge::ask_reset_in_settings(cx);
            Ok(json!({ "status": "confirm" }))
        }
        SocketReset::Run => {
            let steps = script.steps.clone();
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(100))
                    .await;
                match crate::mac::permissions::spawn_reset_and_clear(&script) {
                    Ok(()) => crate::mac::native::quit(),
                    Err(error) => tracing::warn!("reset permissions: {error}"),
                }
            })
            .detach();
            Ok(json!({ "status": "resetting", "pid": std::process::id(), "steps": steps }))
        }
    }
}

pub(super) fn agent_ready(p: &Args<'_>, cx: &mut AsyncApp) -> Value {
    // Stored and logged in English; `shell::shown_client` says it
    // in the UI's language.
    let client = super::wire::agent_ready_client(p);
    crate::control::ui_bridge::agent_ready(client, cx);
    json!({})
}

pub(super) async fn request_help(
    core: &Entity<Core>,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let id = display(core, p, true, cx)?;
    let super::wire::RequestHelpParams {
        reason,
        steps,
        answers,
    } = super::wire::request_help_params(p)?;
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

fn answer_help_note() -> Value {
    json!({ "action": "helpAnswered", "by": "chat" })
}

/// The agent relays the user's answer from the conversation. The Help
/// Request ends as Continue, just as it does from the Help Card.
pub(super) fn answer_help(
    core: &Entity<Core>,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let id = display(core, p, true, cx)?;
    let _words = super::wire::answer_help_params(p)?;
    core.update(cx, |c, cx| {
        c.answer(id, Kind::Help, None, Answer::Continue, cx)
            .map_err(|why| ControlError::failed(why.message()))?;
        // The agent relayed it: its next wait needn't hear it.
        c.displays.forget_unheard(id);
        tracing::info!("display {id}: Help Request answered in the conversation");
        crate::mac::recording::note(id, answer_help_note());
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
    let id = display(core, p, super::wire::request_control_is_chat(p), cx)?;
    match super::wire::request_control_params(p)? {
        super::wire::RequestControlParams::Chat { words, to_user } => {
            Ok(chat_control(core, id, &words, to_user, cx))
        }
        // The agent saw its step done after a Done Signal and ends the
        // Takeover itself (ADR 0027). Refused, it says why and asks
        // the user nothing.
        super::wire::RequestControlParams::Resume { signal, reason } => {
            Ok(resume_control(core, id, signal, reason, cx))
        }
        super::wire::RequestControlParams::Ask { reason } => {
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
    }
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

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct ControlWaitKey {
    connection: u64,
    wait_id: u64,
}

thread_local! {
    static CONTROL_WAITS: std::cell::RefCell<ControlWaitTable> =
        std::cell::RefCell::new(ControlWaitTable::new());
}

enum ControlWaitSlot {
    Running {
        generation: u64,
        cancel: futures::channel::oneshot::Sender<()>,
    },
    Cancelled {
        at: std::time::Instant,
        seq: u64,
    },
}

enum WaitRegistration {
    Active {
        generation: u64,
        cancel: futures::channel::oneshot::Receiver<()>,
    },
    AlreadyCancelled,
}

const EARLY_CANCEL_TTL: std::time::Duration = std::time::Duration::from_secs(30);
const MAX_EARLY_CANCELS: usize = 256;

struct ControlWaitTable {
    next_seq: u64,
    slots: std::collections::HashMap<ControlWaitKey, ControlWaitSlot>,
}

impl ControlWaitTable {
    fn new() -> Self {
        Self {
            next_seq: 1,
            slots: std::collections::HashMap::new(),
        }
    }

    fn alloc_seq(&mut self) -> u64 {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1).max(1);
        seq
    }

    fn prune_expired(&mut self) {
        self.slots.retain(|_, slot| {
            !matches!(slot, ControlWaitSlot::Cancelled { at, .. } if at.elapsed() > EARLY_CANCEL_TTL)
        });
    }

    fn evict_excess_early_cancels(&mut self) {
        loop {
            let mut count = 0usize;
            let mut oldest: Option<(ControlWaitKey, std::time::Instant, u64)> = None;
            for (&key, slot) in &self.slots {
                if let ControlWaitSlot::Cancelled { at, seq } = *slot {
                    count += 1;
                    if oldest.is_none_or(|(_, old_at, old_seq)| (at, seq) < (old_at, old_seq)) {
                        oldest = Some((key, at, seq));
                    }
                }
            }
            if count < MAX_EARLY_CANCELS {
                break;
            }
            let Some((key, _, _)) = oldest else {
                break;
            };
            self.slots.remove(&key);
        }
    }

    fn register(&mut self, key: ControlWaitKey) -> WaitRegistration {
        self.prune_expired();
        if matches!(
            self.slots.get(&key),
            Some(ControlWaitSlot::Cancelled { .. })
        ) {
            self.slots.remove(&key);
            return WaitRegistration::AlreadyCancelled;
        }
        let generation = self.alloc_seq();
        let (tx, rx) = futures::channel::oneshot::channel();
        if let Some(ControlWaitSlot::Running { cancel: prev, .. }) = self.slots.insert(
            key,
            ControlWaitSlot::Running {
                generation,
                cancel: tx,
            },
        ) {
            prev.send(()).ok();
        }
        WaitRegistration::Active {
            generation,
            cancel: rx,
        }
    }

    fn cancel(&mut self, key: ControlWaitKey) {
        self.prune_expired();
        match self.slots.remove(&key) {
            Some(ControlWaitSlot::Running { cancel: stop, .. }) => {
                stop.send(()).ok();
            }
            Some(ControlWaitSlot::Cancelled { .. }) | None => {
                self.evict_excess_early_cancels();
                let seq = self.alloc_seq();
                self.slots.insert(
                    key,
                    ControlWaitSlot::Cancelled {
                        at: std::time::Instant::now(),
                        seq,
                    },
                );
            }
        }
    }

    fn finish(&mut self, key: ControlWaitKey, generation: u64) {
        if matches!(
            self.slots.get(&key),
            Some(ControlWaitSlot::Running { generation: current, .. }) if *current == generation
        ) {
            self.slots.remove(&key);
        }
    }
}

fn register_control_wait(key: ControlWaitKey) -> WaitRegistration {
    CONTROL_WAITS.with(|w| w.borrow_mut().register(key))
}

fn cancel_control_wait(key: ControlWaitKey) {
    CONTROL_WAITS.with(|w| w.borrow_mut().cancel(key));
}

struct ControlWaiting(Option<(ControlWaitKey, u64)>);

impl Drop for ControlWaiting {
    fn drop(&mut self) {
        if let Some((key, generation)) = self.0 {
            CONTROL_WAITS.with(|w| w.borrow_mut().finish(key, generation));
        }
    }
}

struct RegisteredControlWait {
    cancel: futures::future::Fuse<futures::channel::oneshot::Receiver<()>>,
    _idle_sender: Option<futures::channel::oneshot::Sender<()>>,
    _guard: ControlWaiting,
}

fn begin_control_wait(
    connection: u64,
    wait_id: Option<u64>,
) -> Result<RegisteredControlWait, ControlError> {
    let Some(wait_id) = wait_id else {
        let (never, idle) = futures::channel::oneshot::channel();
        return Ok(RegisteredControlWait {
            cancel: idle.fuse(),
            _idle_sender: Some(never),
            _guard: ControlWaiting(None),
        });
    };
    let key = ControlWaitKey {
        connection,
        wait_id,
    };
    match register_control_wait(key) {
        WaitRegistration::AlreadyCancelled => Err(ControlError::failed("the wait was cancelled")),
        WaitRegistration::Active { generation, cancel } => Ok(RegisteredControlWait {
            cancel: cancel.fuse(),
            _idle_sender: None,
            _guard: ControlWaiting(Some((key, generation))),
        }),
    }
}

pub(super) fn cancel_wait_for_control(
    connection: u64,
    p: &Args<'_>,
) -> Result<Value, ControlError> {
    let wait_id = super::wire::cancel_wait_params(p)?;
    cancel_control_wait(ControlWaitKey {
        connection,
        wait_id,
    });
    Ok(json!({ "cancelled": true }))
}

pub(super) async fn wait_for_control(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let cancelled = || ControlError::failed("the wait was cancelled");
    let super::wire::WaitForControlParams {
        timeout_seconds,
        done_signals,
        wait_id,
    } = super::wire::wait_for_control_params(p);
    let mut registered = begin_control_wait(connection, wait_id)?;
    let mut cancel = &mut registered.cancel;
    let id = display(core, p, false, cx)?;
    // The MCP server tells the agent when the user may be done
    // with a Takeover (ADR 0027). One built earlier doesn't know
    // that answer, and hears only the hand-back.
    let hearing = Hearing::new(std::time::Instant::now(), timeout_seconds, done_signals);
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
            let answered = |woken: Result<Woken, _>| {
                woken.unwrap_or_else(|_| Woken::of(None, Resolution::Ended))
            };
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
                            _ = cancel => return Err(cancelled()),
                            woken = rx => break answered(woken),
                            () = sleep => {}
                        }
                    }
                    Step::Look {
                        signal: found,
                        budget,
                    } => {
                        let bg = cx.background_executor().clone();
                        let shot = match bounded_look(
                            budget,
                            &mut *cancel,
                            &mut rx,
                            || look_at(core, id, cx),
                            |span| bg.timer(span),
                        )
                        .await
                        {
                            LookOutcome::Cancelled => return Err(cancelled()),
                            LookOutcome::Woken(woken) => break answered(woken),
                            LookOutcome::Shot(shot) => shot,
                        };
                        // Told only if it still stands: the user
                        // may have come back meanwhile.
                        let heard = core.update(cx, |c, cx| {
                            c.user_input(cx);
                            c.displays
                                .hear_done_signal(id, found.id, std::time::Instant::now())
                        });
                        if let Some(signal) = heard {
                            tracing::info!(
                                "display {id}: a wait for control hears Done Signal {}: {}",
                                signal.id,
                                signal.signal.tag()
                            );
                            done = Some((signal, shot));
                            break unanswered(cx);
                        }
                        tracing::info!(
                            "display {id}: Done Signal {} was withdrawn while the wait looked",
                            found.id
                        );
                    }
                }
            }
        }
    };
    Ok(format_wait_reply(core, id, &woken, done, cx))
}

enum LookOutcome<W> {
    Cancelled,
    Woken(W),
    Shot(Option<Value>),
}

async fn bounded_look<C, R, L, T, W>(
    budget: std::time::Duration,
    mut cancel: &mut C,
    mut rx: &mut R,
    make_look: impl FnOnce() -> L,
    make_timer: impl FnOnce(std::time::Duration) -> T,
) -> LookOutcome<W>
where
    C: futures::future::FusedFuture + Unpin,
    R: futures::future::FusedFuture<Output = W> + Unpin,
    L: Future<Output = Option<Value>>,
    T: Future<Output = ()>,
{
    if budget.is_zero() {
        return futures::select_biased! {
            _ = cancel => LookOutcome::Cancelled,
            woken = rx => LookOutcome::Woken(woken),
            default => LookOutcome::Shot(None),
        };
    }
    let look = FutureExt::fuse(make_look());
    let limit = FutureExt::fuse(make_timer(budget));
    futures::pin_mut!(look, limit);
    // A look that fails or takes too long still leaves the news.
    futures::select_biased! {
        _ = cancel => LookOutcome::Cancelled,
        woken = rx => LookOutcome::Woken(woken),
        shot = look => LookOutcome::Shot(shot),
        () = limit => LookOutcome::Shot(None),
    }
}

fn format_wait_reply(
    core: &Entity<Core>,
    id: crate::model::DisplayId,
    woken: &Woken,
    done: Option<(agent_screen_model::takeover_end::Current, Option<Value>)>,
    cx: &AsyncApp,
) -> Value {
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
        .then(|| crate::num::round_u64(crate::mac::ime::user_idle().floor()));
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
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait_key(connection: u64, wait_id: u64) -> ControlWaitKey {
        ControlWaitKey {
            connection,
            wait_id,
        }
    }

    fn register_active(key: ControlWaitKey) -> (u64, futures::channel::oneshot::Receiver<()>) {
        match register_control_wait(key) {
            WaitRegistration::Active { generation, cancel } => (generation, cancel),
            WaitRegistration::AlreadyCancelled => panic!("wait must register"),
        }
    }

    #[test]
    fn answer_help_timeline_note_omits_user_instruction() {
        let note = answer_help_note();
        assert_eq!(note, json!({ "action": "helpAnswered", "by": "chat" }));
        assert!(note.get("instruction").is_none());
    }

    #[test]
    fn control_wait_cancel_wakes_running_wait_and_handles_early_cancel() {
        let key1 = wait_key(10, 1);
        let (gen1, mut rx) = register_active(key1);
        let _guard = ControlWaiting(Some((key1, gen1)));
        cancel_control_wait(wait_key(20, 1));
        assert!(rx.try_recv().unwrap().is_none());
        cancel_control_wait(key1);
        assert_eq!(rx.try_recv().unwrap(), Some(()));

        let key2 = wait_key(10, 2);
        cancel_control_wait(key2);
        assert!(matches!(
            register_control_wait(key2),
            WaitRegistration::AlreadyCancelled
        ));

        let key3 = wait_key(10, 3);
        let (gen3, _rx3) = register_active(key3);
        drop(ControlWaiting(Some((key3, gen3))));
        CONTROL_WAITS.with(|w| assert!(!w.borrow().slots.contains_key(&key3)));
    }

    #[test]
    fn early_cancel_slots_stay_bounded_and_evict_oldest_on_cancel_traffic() {
        let mut table = ControlWaitTable::new();
        for id in 0..u64::try_from(MAX_EARLY_CANCELS + 20).unwrap() {
            table.cancel(wait_key(99, id));
        }
        let cancelled = table
            .slots
            .values()
            .filter(|slot| matches!(slot, ControlWaitSlot::Cancelled { .. }))
            .count();
        assert_eq!(cancelled, MAX_EARLY_CANCELS);
        assert!(!table.slots.contains_key(&wait_key(99, 0)));
        assert!(table.slots.contains_key(&wait_key(
            99,
            u64::try_from(MAX_EARLY_CANCELS + 19).unwrap()
        )));
    }

    #[test]
    fn superseded_wait_drop_guard_does_not_remove_replacement_wait() {
        let key = wait_key(77, 5);
        let (gen1, mut rx1) = register_active(key);
        let guard1 = ControlWaiting(Some((key, gen1)));
        let (gen2, mut rx2) = register_active(key);
        let guard2 = ControlWaiting(Some((key, gen2)));

        assert_eq!(rx1.try_recv().unwrap(), Some(()));
        drop(guard1);
        assert!(rx2.try_recv().unwrap().is_none());
        cancel_control_wait(key);
        assert_eq!(rx2.try_recv().unwrap(), Some(()));
        drop(guard2);
        CONTROL_WAITS.with(|w| assert!(!w.borrow().slots.contains_key(&key)));
    }

    #[test]
    fn bounded_look_uses_exact_remaining_budget_and_skips_zero_budget() {
        use futures::channel::oneshot;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Duration;

        let pend_look = || futures::future::pending::<Option<Value>>();
        let pend_timer = |_| futures::future::pending::<()>();
        let (look_ran, timer_ran) = (AtomicBool::new(false), AtomicBool::new(false));
        let (_c_tx, c_rx) = oneshot::channel::<()>();
        let (_w_tx, w_rx) = oneshot::channel::<()>();
        let (mut c_rx, mut w_rx) = (c_rx.fuse(), w_rx.fuse());
        let out = futures::executor::block_on(bounded_look(
            Duration::ZERO,
            &mut c_rx,
            &mut w_rx,
            || {
                look_ran.store(true, Ordering::SeqCst);
                async { Some(json!({ "data": "img" })) }
            },
            |_| {
                timer_ran.store(true, Ordering::SeqCst);
                async {}
            },
        ));
        assert!(
            matches!(out, LookOutcome::Shot(None))
                && !look_ran.load(Ordering::SeqCst)
                && !timer_ran.load(Ordering::SeqCst)
        );

        let seen = std::cell::Cell::new(None);
        let out = futures::executor::block_on(bounded_look(
            Duration::from_millis(125),
            &mut c_rx,
            &mut w_rx,
            pend_look,
            |span| {
                seen.set(Some(span));
                async {}
            },
        ));
        assert!(matches!(out, LookOutcome::Shot(None)));
        assert_eq!(seen.get(), Some(Duration::from_millis(125)));

        let (c_tx, c_rx) = oneshot::channel::<()>();
        let (w_tx, w_rx) = oneshot::channel::<u32>();
        let (mut c_rx, mut w_rx) = (c_rx.fuse(), w_rx.fuse());
        w_tx.send(7).unwrap();
        let woken = futures::executor::block_on(bounded_look(
            Duration::from_secs(1),
            &mut c_rx,
            &mut w_rx,
            pend_look,
            pend_timer,
        ));
        assert!(matches!(woken, LookOutcome::Woken(Ok(7))));
        c_tx.send(()).unwrap();
        let (_w2_tx, w2_rx) = oneshot::channel::<u32>();
        let mut w2_rx = w2_rx.fuse();
        let cancelled = futures::executor::block_on(bounded_look(
            Duration::ZERO,
            &mut c_rx,
            &mut w2_rx,
            pend_look,
            pend_timer,
        ));
        assert!(matches!(cancelled, LookOutcome::Cancelled));
    }
}
