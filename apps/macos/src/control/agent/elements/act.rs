//! Executes Accessibility and pointer actions on a resolved element.

use super::super::input::keyboard::app_busy;
use super::super::input::{show_pointer, stopped_input};
use super::values_adapter::AxValues;
use super::{element_center, unreachable_center};
use crate::control::server::ControlError;
use crate::control::{off, shared_app};
use crate::core::Core;
use crate::mac::input::Button;
use crate::mac::{ax, cg};
use crate::model::{DisplayId, WindowTarget};
use agent_screen_model::shared_app::{Center, ClickEnd, ElementPress, Front, element_press};
use gpui::{AsyncApp, Entity};
use std::time::{Duration, Instant};

/// One action on an accessibility element. AX actions reach background apps
/// without focusing them; clicks go through the input forwarder at the
/// element's center.
#[expect(
    clippy::too_many_arguments,
    reason = "element action dispatch threads display, session, target, and action parameters"
)]
pub(in crate::control::agent) async fn act(
    core: &Entity<Core>,
    id: DisplayId,
    window: WindowTarget,
    action: &str,
    opens_menu: bool,
    element: &ax::Element,
    value: Option<String>,
    forwarder: crate::mac::input::Forwarder,
    cx: &mut AsyncApp,
) -> Result<Option<String>, ControlError> {
    let mut note = None;
    let bounds = cg::display_bounds(id);
    let stopped_before = || {
        ControlError::takeover(format!(
            "the user took over display {id} during {action}, and nothing was sent. Call wait_for_control to wait until they hand it back."
        ))
    };
    let stopped_after = || {
        ControlError::takeover(format!(
            "the user took over display {id} during {action}, and nothing more was sent; the action may already have taken effect. Call wait_for_control to wait until they hand it back."
        ))
    };
    if forwarder.agent_stopped() {
        return Err(stopped_before());
    }
    // Each AX call blocks until the app answers, up to the 1 s timeout,
    // and an action that opens a modal holds it all that time.
    let off_main = async |cx: &mut AsyncApp, work: Box<dyn FnOnce(&ax::Element) -> bool + Send>| {
        let element = ax::Sendable(element.clone());
        cx.background_executor()
            .spawn(async move { work(element.get()) })
            .await
    };
    let frame = {
        let element = ax::Sendable(element.clone());
        cx.background_executor()
            .spawn(async move { ax::frame(element.get()) })
            .await
    };
    if forwarder.agent_stopped() {
        return Err(stopped_before());
    }
    let center = frame.map(|f| f.mid()).filter(|c| bounds.contains(*c));
    let perform = async |name: &'static str, cx: &mut AsyncApp| -> Result<bool, ControlError> {
        if forwarder.agent_stopped() {
            return Err(stopped_before());
        }
        if let Some(c) = center {
            show_pointer(core, id, c, true, cx);
        }
        let stop_check = forwarder.clone();
        let pid = window.pid;
        let done = off_main(
            cx,
            Box::new(move |e| {
                if stop_check.agent_stopped() {
                    return false;
                }
                ax::try_action_if(e, name, || {
                    if opens_menu && !stop_check.agent_stopped() {
                        crate::mac::menu_guard::before_menu(pid);
                    }
                    !stop_check.agent_stopped()
                })
                .unwrap_or(false)
            }),
        )
        .await;
        if forwarder.agent_stopped() {
            return Err(if done {
                stopped_after()
            } else {
                stopped_before()
            });
        }
        Ok(done)
    };
    // The window the click went to, if any.
    // `own`: the element's own windows, for a click that stands for its
    // press, which goes out only to one of them.
    let click = async |button: Button,
                       count: i64,
                       own: Option<Vec<u32>>,
                       cx: &mut AsyncApp|
           -> Result<Option<WindowTarget>, ControlError> {
        if forwarder.agent_stopped() {
            return Err(stopped_input(id, "the click", false));
        }
        let c = center.ok_or_else(|| {
            ControlError::failed("the element has no visible frame on the display")
        })?;
        shared_app::posted_press_allowed(c, "click", cx).await?;
        if forwarder.agent_stopped() {
            return Err(stopped_input(id, "the click", false));
        }
        show_pointer(core, id, c, true, cx);
        let clicked = forwarder
            .click_in(c, button, count, Default::default(), own, true, None)
            .await;
        if clicked.stopped {
            return Err(stopped_input(id, "the click", clicked.hit.is_some()));
        }
        if clicked.hit.is_none()
            && let Some(busy) = app_busy(core, &forwarder, cx).await
        {
            return Err(busy);
        }
        match clicked.end() {
            // The user went back to their window of the app during the
            // wait before the press: nothing was sent, and it waits in the
            // Input Queue as a click (`element_action`).
            ClickEnd::Wait => Err(shared_app::took_focus(clicked.front_took.unwrap_or(window))),
            // A double click cut after its first press: final, never
            // queued, so it is never pressed more times than asked.
            ClickEnd::Partial => Err(shared_app::partial_click(count)),
            ClickEnd::Sent | ClickEnd::Nothing => Ok(clicked.hit),
        }
    };
    // A click that stands for a press: it goes out only while the window
    // at the element's center is the element's own, checked as the press
    // goes out, and None means nothing was sent.
    let press_click = async |cx: &mut AsyncApp| -> Result<(), ControlError> {
        let (_, own) = element_center(element, window, center, cx).await;
        if click(Button::Left, 1, Some(own), cx).await?.is_none() {
            return Err(ControlError::failed(
                "as the click went out, the window at the element's center was not the element's own, or there was none, so nothing was sent and the element was not pressed. Take a screenshot and get_window_state before you retry",
            ));
        }
        Ok(())
    };
    match action {
        "press" => {
            // Dia answers AXPress with success on an element that lists
            // none and does nothing (#219): such a press is a click.
            let listed = off_main(
                cx,
                Box::new(|e| ax::actions(e).iter().any(|a| a == "AXPress")),
            )
            .await;
            let (front, _) = shared_app::front(window, cx).await;
            let user_window = !listed
                && front == Front::FocusUnknown
                && shared_app::user_window(window.pid, cx).await;
            let at = match listed {
                true => Center::Window,
                false => element_center(element, window, center, cx).await.0,
            };
            match element_press(listed, front, user_window, at) {
                ElementPress::Ax => {
                    if !perform("AXPress", cx).await? {
                        press_click(cx).await?;
                    }
                }
                ElementPress::PostedClick => {
                    press_click(cx).await?;
                    note = Some(UNLISTED_PRESS_NOTE.to_string());
                }
                ElementPress::WaitForFront => {
                    return Err(shared_app::unlisted_press(window, cx).await);
                }
                ElementPress::Refuse(at) => {
                    return Err(ControlError::failed(format!(
                        "the element lists no accessibility press, so it takes a click at its center, and nothing was sent: {}.",
                        unreachable_center(at)
                    )));
                }
            }
        }
        "click" => _ = click(Button::Left, 1, None, cx).await?,
        "double_click" => _ = click(Button::Left, 2, None, cx).await?,
        "right_click" => _ = click(Button::Right, 1, None, cx).await?,
        "show_menu" => {
            if !perform("AXShowMenu", cx).await? {
                click(Button::Right, 1, None, cx).await?;
            }
        }
        "focus" => {
            if forwarder.agent_stopped() {
                return Err(stopped_before());
            }
            let stop_check = forwarder.clone();
            let item = ax::Sendable(element.clone());
            let focused = off(cx, move || {
                if stop_check.agent_stopped() {
                    return None;
                }
                ax::set_attribute_result_if(
                    item.get(),
                    "AXFocused",
                    objc2_core_foundation::CFBoolean::new(true),
                    || !stop_check.agent_stopped(),
                )
            })
            .await;
            match focused {
                None => {
                    if forwarder.agent_stopped() {
                        return Err(stopped_before());
                    }
                    return Err(ControlError::failed("the element cannot take focus"));
                }
                Some(ax::Action::NotTaken) => {
                    if forwarder.agent_stopped() {
                        return Err(stopped_before());
                    }
                    return Err(ControlError::failed("the element cannot take focus"));
                }
                Some(ax::Action::Done) => {
                    if forwarder.agent_stopped() {
                        return Err(stopped_after());
                    }
                }
                Some(ax::Action::Unsure(err)) => {
                    if forwarder.agent_stopped() {
                        return Err(stopped_after());
                    }
                    return Err(ControlError::failed(format!(
                        "the focus write may have taken effect, but macOS could not confirm it ({err:?}); take a screenshot before retrying"
                    )));
                }
            }
        }
        "set_value" => {
            let value =
                value.ok_or_else(|| ControlError::invalid("value is required for set_value"))?;
            let mut access = AxValues {
                secure: false,
                started: Instant::now(),
                core,
                element,
                window,
                forwarder,
                bounds,
                id,
                cx,
            };
            note = crate::control::values::set_value(&mut access, id, &value).await?;
        }
        "insert_text" => {
            let value =
                value.ok_or_else(|| ControlError::invalid("value is required for insert_text"))?;
            // Replacing the selection through accessibility is a paste that
            // needs no focus and no pasteboard.
            let stopped = forwarder.clone();
            enum InsertAttempt {
                StoppedBeforeWrite,
                Refused,
                Polled(crate::control::values::InsertOutcome),
            }
            let item = ax::Sendable(element.clone());
            let attempt = off(cx, move || {
                let e = item.get();
                if stopped.agent_stopped() {
                    return InsertAttempt::StoppedBeforeWrite;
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

                    fn recv_bounded(
                        &mut self,
                        deadline: Instant,
                        stopped: &dyn Fn() -> bool,
                    ) -> Option<AxReadMsg> {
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
                            match resp_rx.recv_timeout(left.min(crate::control::values::READ_SLICE))
                            {
                                Ok(msg) => {
                                    if stopped() || Instant::now() >= deadline {
                                        self.poisoned = true;
                                        return None;
                                    }
                                    return Some(msg);
                                }
                                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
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
                            let (req_tx, req_rx) =
                                std::sync::mpsc::sync_channel::<(Instant, bool)>(1);
                            let (resp_tx, resp_rx) = std::sync::mpsc::sync_channel::<AxReadMsg>(2);
                            let item = ax::Sendable(self.item.get().clone());
                            let spawned = std::thread::Builder::new()
                                .name("ax-value-read".into())
                                .spawn(move || {
                                    while let Ok((deadline, with_selection)) = req_rx.recv() {
                                        let val = ax::try_string_attribute_until(
                                            item.get(),
                                            "AXValue",
                                            deadline,
                                        );
                                        let want_sel = with_selection
                                            && matches!(val, ax::StringRead::Text(_));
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
                        let Some(AxReadMsg::Value(val)) = self.recv_bounded(deadline, stopped)
                        else {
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

                    fn read(
                        &mut self,
                        deadline: Instant,
                        stopped: &dyn Fn() -> bool,
                    ) -> ax::StringRead {
                        self.read_with_selection(deadline, false, stopped).0
                    }
                }
                let mut reader = InFlightAxRead::new(e);
                let baseline_deadline = Instant::now() + Duration::from_millis(200);
                let (before, before_selection) =
                    reader
                        .read_with_selection(baseline_deadline, true, &|| stopped.agent_stopped());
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
                    &objc2_core_foundation::CFString::from_str(&value),
                    || !stopped.agent_stopped(),
                ) {
                    None if stopped.agent_stopped() => return InsertAttempt::StoppedBeforeWrite,
                    None | Some(ax::Action::NotTaken) => return InsertAttempt::Refused,
                    Some(ax::Action::Done) => true,
                    Some(ax::Action::Unsure(_)) => {
                        if stopped.agent_stopped() {
                            return InsertAttempt::Polled(
                                crate::control::values::InsertOutcome::Stopped,
                            );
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
                    &value,
                    secure,
                    write_confirmed,
                    |_budget| reader.read(readback_deadline, &|| stopped.agent_stopped()),
                    std::thread::sleep,
                    || started.elapsed(),
                    || stopped.agent_stopped(),
                );
                InsertAttempt::Polled(outcome)
            })
            .await;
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
        }
        "increment" | "decrement" => {
            if forwarder.agent_stopped() {
                return Err(stopped_before());
            }
            let name = if action == "increment" {
                "AXIncrement"
            } else {
                "AXDecrement"
            };
            let stop_check = forwarder.clone();
            let item = ax::Sendable(element.clone());
            let answer = off(cx, move || {
                if stop_check.agent_stopped() {
                    return None;
                }
                ax::action_result_if(item.get(), name, || !stop_check.agent_stopped())
            })
            .await;
            match answer {
                None => {
                    if forwarder.agent_stopped() {
                        return Err(stopped_before());
                    }
                    return Err(ControlError::failed(format!(
                        "Accessibility did not confirm {action}. The control may not support it, or the app may have acted before its response timed out. Inspect the current value before retrying; no fallback click was sent."
                    )));
                }
                Some(ax::Action::NotTaken) => {
                    if forwarder.agent_stopped() {
                        return Err(stopped_before());
                    }
                    return Err(ControlError::failed(format!(
                        "Accessibility did not confirm {action}. The control may not support it, or the app may have acted before its response timed out. Inspect the current value before retrying; no fallback click was sent."
                    )));
                }
                Some(ax::Action::Done) => {
                    if forwarder.agent_stopped() {
                        return Err(stopped_after());
                    }
                }
                Some(ax::Action::Unsure(_)) => {
                    if forwarder.agent_stopped() {
                        return Err(stopped_after());
                    }
                    return Err(ControlError::failed(format!(
                        "Accessibility did not confirm {action}. The control may not support it, or the app may have acted before its response timed out. Inspect the current value before retrying; no fallback click was sent."
                    )));
                }
            }
        }
        "scroll_into_view" => {
            if !perform("AXScrollToVisible", cx).await? {
                return Err(ControlError::failed("the element cannot scroll into view"));
            }
        }
        other => return Err(ControlError::invalid(format!("unknown action {other}"))),
    }
    Ok(note)
}

/// The window an element is in, and its host process. Falls back to the
/// inspected `fallback` window when the element sits inside an `AXSheet` or a
/// hosted `.xpc`/`.appex` view whose `AXWindow` is unnumbered or off-screen
/// (#205).
pub(in crate::control::agent) fn popup_window(
    element: &ax::Element,
    fallback: WindowTarget,
) -> Option<WindowTarget> {
    let window_id = ax::enclosing_window_id(element)
        .or_else(|| ax::element_attribute(element, "AXWindow").and_then(|w| ax::window_id(&w)));
    if let Some(window_id) = window_id
        && cg::window_bounds(window_id).is_some()
        && let Some(pid) = ax::pid_of(element)
    {
        if pid != fallback.pid && cg::is_remote_view_service(pid) {
            return Some(fallback);
        }
        return Some(WindowTarget { pid, window_id });
    }
    if ax::belongs(element, fallback, false) == Some(true) {
        return Some(fallback);
    }
    None
}

/// act_on_element's press on an element that lists no AXPress (#219).
const UNLISTED_PRESS_NOTE: &str = "The element lists no accessibility press, as a page element in Dia doesn't, so the press went in as a background click at its center. Take a screenshot to see what it did.";

/// What an agent hears after pressing a menu item of an app built on VS
/// Code, such as Cursor: with the terminal focused, Edit > Find opened the
/// terminal's find box (`cargo e2e cursormenu`).
pub(in crate::control::agent) const VS_CODE_MENU_NOTE: &str = "This app is built on VS Code. It ran this menu item as the item's keyboard shortcut in whatever has focus, not as the menu's own command, because Electron reports a menu item pressed through accessibility as its shortcut. With the terminal, a panel or an input box focused, the result can differ: Edit > Find opened the terminal's find box. Check the window. To run the command itself, open the Command Palette with key cmd+shift+p, type the command's name and press Return.";

/// What an agent hears after pressing an Electron app's menu item.
pub(in crate::control::agent) const ELECTRON_MENU_NOTE: &str = "This is an Electron app. Electron reports a menu item pressed through accessibility to the app as its keyboard shortcut (event.triggeredByAccelerator is true), and some apps ignore shortcuts while a text field has focus. If the window shows no change, press the item again with real_input: true: once the user allows it, Agent Screen chooses it with a real click on the display's menu bar. Or move focus out of the text field, with a click on an empty part of the window, then press it again.";
