//! `insert_text` on an element: a write to `AXSelectedText` confirmed by
//! reading the value back.

use crate::control::server::ControlError;
use crate::mac::ax;
use crate::model::DisplayId;
use std::time::{Duration, Instant};

pub(super) enum InsertAttempt {
    StoppedBeforeWrite,
    Refused,
    Polled(crate::control::values::InsertOutcome),
}

// Keep ONE AX read in flight bounded strictly by the absolute
// deadline without mutating the shared element's messaging
// timeout, while checking Takeover every `READ_SLICE`. Sends
// `AXValue` immediately before reading `AXSelectedTextRange` so
// a slow selection read never discards an already-valid value
// baseline.
enum AxReadMsg {
    Value(ax::StringRead),
    Selection(Option<(usize, usize)>),
}
struct InFlightAxRead {
    item: ax::Sendable,
    req_tx: Option<std::sync::mpsc::SyncSender<(Instant, bool)>>,
    resp_rx: Option<std::sync::mpsc::Receiver<AxReadMsg>>,
    poisoned: bool,
}
impl InFlightAxRead {
    fn new(e: &ax::Element) -> Self {
        Self {
            item: ax::Sendable(e.clone()),
            req_tx: None,
            resp_rx: None,
            poisoned: false,
        }
    }

    fn recv_bounded(&mut self, deadline: Instant, stopped: &dyn Fn() -> bool) -> Option<AxReadMsg> {
        let resp_rx = self.resp_rx.as_ref()?;
        loop {
            if stopped() {
                self.poisoned = true;
                return None;
            }
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                self.poisoned = true;
                return None;
            };
            match resp_rx.recv_timeout(left.min(crate::control::values::READ_SLICE)) {
                Ok(msg) => {
                    if stopped() || Instant::now() >= deadline {
                        self.poisoned = true;
                        return None;
                    }
                    return Some(msg);
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    self.poisoned = true;
                    return None;
                }
            }
        }
    }

    fn read_with_selection(
        &mut self,
        deadline: Instant,
        with_selection: bool,
        stopped: &dyn Fn() -> bool,
    ) -> (ax::StringRead, Option<(usize, usize)>) {
        if self.poisoned || stopped() || Instant::now() >= deadline {
            return (ax::StringRead::Unavailable, None);
        }
        if self.req_tx.is_none() {
            let (req_tx, req_rx) = std::sync::mpsc::sync_channel::<(Instant, bool)>(1);
            let (resp_tx, resp_rx) = std::sync::mpsc::sync_channel::<AxReadMsg>(2);
            let item = ax::Sendable(self.item.get().clone());
            let spawned = std::thread::Builder::new()
                .name("ax-value-read".into())
                .spawn(move || {
                    while let Ok((deadline, with_selection)) = req_rx.recv() {
                        let val = ax::try_string_attribute_until(item.get(), "AXValue", deadline);
                        let want_sel = with_selection && matches!(val, ax::StringRead::Text(_));
                        if resp_tx.send(AxReadMsg::Value(val)).is_err() {
                            break;
                        }
                        if want_sel {
                            let sel = if Instant::now() < deadline {
                                ax::selected_range(item.get())
                            } else {
                                None
                            };
                            if resp_tx.send(AxReadMsg::Selection(sel)).is_err() {
                                break;
                            }
                        }
                    }
                });
            if spawned.is_err() {
                self.poisoned = true;
                return (ax::StringRead::Unavailable, None);
            }
            self.req_tx = Some(req_tx);
            self.resp_rx = Some(resp_rx);
        }
        let Some(req_tx) = self.req_tx.as_ref() else {
            return (ax::StringRead::Unavailable, None);
        };
        if req_tx.send((deadline, with_selection)).is_err() {
            self.poisoned = true;
            return (ax::StringRead::Unavailable, None);
        }
        let Some(AxReadMsg::Value(val)) = self.recv_bounded(deadline, stopped) else {
            return (ax::StringRead::Unavailable, None);
        };
        let sel = if with_selection && matches!(val, ax::StringRead::Text(_)) {
            match self.recv_bounded(deadline, stopped) {
                Some(AxReadMsg::Selection(sel)) => sel,
                _ => None,
            }
        } else {
            None
        };
        (val, sel)
    }

    fn read(&mut self, deadline: Instant, stopped: &dyn Fn() -> bool) -> ax::StringRead {
        self.read_with_selection(deadline, false, stopped).0
    }
}

/// Writes `value` over the selection and reads it back, off the main thread.
pub(super) fn attempt_insert(
    e: &ax::Element,
    stopped: &crate::mac::input::Forwarder,
    value: &str,
) -> InsertAttempt {
    if stopped.agent_stopped() {
        return InsertAttempt::StoppedBeforeWrite;
    }
    let mut reader = InFlightAxRead::new(e);
    let baseline_deadline = Instant::now() + Duration::from_millis(200);
    let (before, before_selection) =
        reader.read_with_selection(baseline_deadline, true, &|| stopped.agent_stopped());
    if stopped.agent_stopped() {
        return InsertAttempt::StoppedBeforeWrite;
    }
    let secure = ax::is_secure_field(e);
    if !ax::settable(e, "AXSelectedText") {
        return InsertAttempt::Refused;
    }
    if stopped.agent_stopped() {
        return InsertAttempt::StoppedBeforeWrite;
    }
    // Use `set_attribute_result_if` so Takeover during the App Turn
    // wait aborts before touching Accessibility, while uncertain
    // errors/timeouts still run readback and never report success
    // without positive text confirmation.
    let write_confirmed = match ax::set_attribute_result_if(
        e,
        "AXSelectedText",
        &objc2_core_foundation::CFString::from_str(value),
        || !stopped.agent_stopped(),
    ) {
        None if stopped.agent_stopped() => return InsertAttempt::StoppedBeforeWrite,
        None | Some(ax::Action::NotTaken) => return InsertAttempt::Refused,
        Some(ax::Action::Done) => true,
        Some(ax::Action::Unsure(_)) => {
            if stopped.agent_stopped() {
                return InsertAttempt::Polled(crate::control::values::InsertOutcome::Stopped);
            }
            false
        }
    };
    if reader.poisoned {
        reader = InFlightAxRead::new(e);
    }
    let started = Instant::now();
    let readback_deadline = started + crate::control::values::INSERT_BUDGET;
    let outcome = crate::control::values::inserted_read(
        &before,
        before_selection,
        value,
        secure,
        write_confirmed,
        |_budget| reader.read(readback_deadline, &|| stopped.agent_stopped()),
        std::thread::sleep,
        || started.elapsed(),
        || stopped.agent_stopped(),
    );
    InsertAttempt::Polled(outcome)
}

/// What a finished attempt means for the agent.
pub(super) fn insert_verdict(
    attempt: &InsertAttempt,
    forwarder: &crate::mac::input::Forwarder,
    id: DisplayId,
) -> Result<(), ControlError> {
    match attempt {
        InsertAttempt::StoppedBeforeWrite => {
            return Err(ControlError::takeover(format!(
                "the user took over display {id} during insert_text, and nothing was sent. Call wait_for_control to wait until they hand it back."
            )));
        }
        InsertAttempt::Polled(crate::control::values::InsertOutcome::Stopped) => {
            return Err(ControlError::takeover(format!(
                "the user took over display {id} during insert_text, and nothing more was sent; the text may already be in. Call wait_for_control to wait until they hand it back."
            )));
        }
        InsertAttempt::Polled(crate::control::values::InsertOutcome::Applied) => {
            if forwarder.agent_stopped() {
                return Err(ControlError::takeover(format!(
                    "the user took over display {id} during insert_text, and nothing more was sent; the text may already be in. Call wait_for_control to wait until they hand it back."
                )));
            }
        }
        InsertAttempt::Polled(crate::control::values::InsertOutcome::ChangedOther) => {
            if forwarder.agent_stopped() {
                return Err(ControlError::takeover(format!(
                    "the user took over display {id} during insert_text, and nothing more was sent; the text may already be in. Call wait_for_control to wait until they hand it back."
                )));
            }
            return Err(ControlError::failed(
                "inserted text into the element and its value changed or became unreadable without confirming the exact text; inspect the field before retrying so text isn't typed twice",
            ));
        }
        InsertAttempt::Polled(crate::control::values::InsertOutcome::TimedOut) => {
            if forwarder.agent_stopped() {
                return Err(ControlError::takeover(format!(
                    "the user took over display {id} during insert_text, and nothing more was sent; the text may already be in. Call wait_for_control to wait until they hand it back."
                )));
            }
            return Err(ControlError::failed(
                "inserted text into the element, but Accessibility timed out verifying the updated value; inspect the field before retrying so text isn't typed twice",
            ));
        }
        InsertAttempt::Polled(crate::control::values::InsertOutcome::WriteUncertain) => {
            if forwarder.agent_stopped() {
                return Err(ControlError::takeover(format!(
                    "the user took over display {id} during insert_text, and nothing more was sent; the text may already be in. Call wait_for_control to wait until they hand it back."
                )));
            }
            return Err(ControlError::failed(
                "Accessibility reported an error or timeout while inserting text and did not confirm the updated value; inspect the field before retrying so text isn't typed twice",
            ));
        }
        InsertAttempt::Refused
        | InsertAttempt::Polled(crate::control::values::InsertOutcome::Unchanged) => {
            return Err(ControlError::failed(
                "the element takes no inserted text; focus it and type instead",
            ));
        }
    }
    Ok(())
}
