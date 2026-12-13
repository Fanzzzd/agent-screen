//! Executes Accessibility and pointer actions on a resolved element.

use super::super::input::keyboard::app_busy;
use super::super::input::{show_pointer, stopped_input};
use super::insert_text;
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
use std::time::Instant;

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
    let bounds = cg::display_bounds(id);
    let mut act = Act {
        core,
        id,
        window,
        action,
        opens_menu,
        element,
        forwarder,
        center: None,
    };
    if act.forwarder.agent_stopped() {
        return Err(act.stopped_before());
    }
    let frame = {
        let element = ax::Sendable(element.clone());
        cx.background_executor()
            .spawn(async move { ax::frame(element.get()) })
            .await
    };
    if act.forwarder.agent_stopped() {
        return Err(act.stopped_before());
    }
    act.center = frame.map(|f| f.mid()).filter(|c| bounds.contains(*c));
    let mut note = None;
    match action {
        "press" => note = act.press(cx).await?,
        "click" => _ = act.click(Button::Left, 1, None, cx).await?,
        "double_click" => _ = act.click(Button::Left, 2, None, cx).await?,
        "right_click" => _ = act.click(Button::Right, 1, None, cx).await?,
        "show_menu" => {
            if !act.perform("AXShowMenu", cx).await? {
                act.click(Button::Right, 1, None, cx).await?;
            }
        }
        "focus" => act.focus(cx).await?,
        "set_value" => {
            let value =
                value.ok_or_else(|| ControlError::invalid("value is required for set_value"))?;
            let mut access = AxValues {
                secure: false,
                started: Instant::now(),
                core,
                element,
                window,
                forwarder: act.forwarder.clone(),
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
            let stopped = act.forwarder.clone();
            let item = ax::Sendable(element.clone());
            let attempt = off(cx, move || {
                insert_text::attempt_insert(item.get(), &stopped, &value)
            })
            .await;
            insert_text::insert_verdict(&attempt, &act.forwarder, id)?;
        }
        "increment" | "decrement" => act.step(cx).await?,
        "scroll_into_view" => {
            if !act.perform("AXScrollToVisible", cx).await? {
                return Err(ControlError::failed("the element cannot scroll into view"));
            }
        }
        other => return Err(ControlError::invalid(format!("unknown action {other}"))),
    }
    Ok(note)
}

/// The element an action works on, with what each kind of action needs.
struct Act<'a> {
    core: &'a Entity<Core>,
    id: DisplayId,
    window: WindowTarget,
    action: &'a str,
    opens_menu: bool,
    element: &'a ax::Element,
    forwarder: crate::mac::input::Forwarder,
    /// The element's center, when it is on the display.
    center: Option<(f64, f64)>,
}

impl Act<'_> {
    fn stopped_before(&self) -> ControlError {
        ControlError::takeover(format!(
            "the user took over display {} during {}, and nothing was sent. Call wait_for_control to wait until they hand it back.",
            self.id, self.action
        ))
    }

    fn stopped_after(&self) -> ControlError {
        ControlError::takeover(format!(
            "the user took over display {} during {}, and nothing more was sent; the action may already have taken effect. Call wait_for_control to wait until they hand it back.",
            self.id, self.action
        ))
    }

    /// Each AX call blocks until the app answers, up to the 1 s timeout,
    /// and an action that opens a modal holds it all that time.
    async fn off_main(
        &self,
        cx: &mut AsyncApp,
        work: Box<dyn FnOnce(&ax::Element) -> bool + Send>,
    ) -> bool {
        let element = ax::Sendable(self.element.clone());
        cx.background_executor()
            .spawn(async move { work(element.get()) })
            .await
    }

    async fn perform(&self, name: &'static str, cx: &mut AsyncApp) -> Result<bool, ControlError> {
        if self.forwarder.agent_stopped() {
            return Err(self.stopped_before());
        }
        if let Some(c) = self.center {
            show_pointer(self.core, self.id, c, true, cx);
        }
        let stop_check = self.forwarder.clone();
        let pid = self.window.pid;
        let opens_menu = self.opens_menu;
        let done = self
            .off_main(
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
        if self.forwarder.agent_stopped() {
            return Err(if done {
                self.stopped_after()
            } else {
                self.stopped_before()
            });
        }
        Ok(done)
    }

    /// The window the click went to, if any.
    /// `own`: the element's own windows, for a click that stands for its
    /// press, which goes out only to one of them.
    async fn click(
        &self,
        button: Button,
        count: i64,
        own: Option<Vec<u32>>,
        cx: &mut AsyncApp,
    ) -> Result<Option<WindowTarget>, ControlError> {
        let (id, forwarder) = (self.id, &self.forwarder);
        if forwarder.agent_stopped() {
            return Err(stopped_input(id, "the click", false));
        }
        let c = self.center.ok_or_else(|| {
            ControlError::failed("the element has no visible frame on the display")
        })?;
        shared_app::posted_press_allowed(c, "click", cx).await?;
        if forwarder.agent_stopped() {
            return Err(stopped_input(id, "the click", false));
        }
        show_pointer(self.core, id, c, true, cx);
        let clicked = forwarder
            .click_in(
                c,
                button,
                count,
                crate::keychord::Modifiers::default(),
                own,
                true,
                None,
            )
            .await;
        if clicked.stopped {
            return Err(stopped_input(id, "the click", clicked.hit.is_some()));
        }
        if clicked.hit.is_none()
            && let Some(busy) = app_busy(self.core, forwarder, cx).await
        {
            return Err(busy);
        }
        match clicked.end() {
            // The user went back to their window of the app during the
            // wait before the press: nothing was sent, and it waits in the
            // Input Queue as a click (`element_action`).
            ClickEnd::Wait => Err(shared_app::took_focus(
                clicked.front_took.unwrap_or(self.window),
            )),
            // A double click cut after its first press: final, never
            // queued, so it is never pressed more times than asked.
            ClickEnd::Partial => Err(shared_app::partial_click(count)),
            ClickEnd::Sent | ClickEnd::Nothing => Ok(clicked.hit),
        }
    }

    /// A click that stands for a press: it goes out only while the window
    /// at the element's center is the element's own, checked as the press
    /// goes out, and None means nothing was sent.
    async fn press_click(&self, cx: &mut AsyncApp) -> Result<(), ControlError> {
        let (_, own) = element_center(self.element, self.window, self.center, cx).await;
        if self.click(Button::Left, 1, Some(own), cx).await?.is_none() {
            return Err(ControlError::failed(
                "as the click went out, the window at the element's center was not the element's own, or there was none, so nothing was sent and the element was not pressed. Take a screenshot and get_window_state before you retry",
            ));
        }
        Ok(())
    }

    /// `press`: an accessibility press, or a click for an element that
    /// lists none. Returns the note an unlisted press earns.
    async fn press(&self, cx: &mut AsyncApp) -> Result<Option<String>, ControlError> {
        let window = self.window;
        // Dia answers AXPress with success on an element that lists
        // none and does nothing (#219): such a press is a click.
        let listed = self
            .off_main(
                cx,
                Box::new(|e| ax::actions(e).iter().any(|a| a == "AXPress")),
            )
            .await;
        let (front, _) = shared_app::front(window, cx).await;
        let user_window = !listed
            && front == Front::FocusUnknown
            && shared_app::user_window(window.pid, cx).await;
        let at = if listed {
            Center::Window
        } else {
            element_center(self.element, window, self.center, cx)
                .await
                .0
        };
        match element_press(listed, front, user_window, at) {
            ElementPress::Ax => {
                if !self.perform("AXPress", cx).await? {
                    self.press_click(cx).await?;
                }
                Ok(None)
            }
            ElementPress::PostedClick => {
                self.press_click(cx).await?;
                Ok(Some(UNLISTED_PRESS_NOTE.to_string()))
            }
            ElementPress::WaitForFront => Err(shared_app::unlisted_press(window, cx).await),
            ElementPress::Refuse(at) => Err(ControlError::failed(format!(
                "the element lists no accessibility press, so it takes a click at its center, and nothing was sent: {}.",
                unreachable_center(at)
            ))),
        }
    }

    /// What a write to the element answered, as the agent hears it:
    /// `refused` words the failure for an answer that did not take.
    fn written(
        &self,
        answer: Option<ax::Action>,
        refused: impl FnOnce(&Option<ax::Action>) -> ControlError,
    ) -> Result<(), ControlError> {
        let stopped = self.forwarder.agent_stopped();
        match answer {
            Some(ax::Action::Done) if !stopped => Ok(()),
            Some(ax::Action::Done) => Err(self.stopped_after()),
            Some(ax::Action::Unsure(_)) if stopped => Err(self.stopped_after()),
            None | Some(ax::Action::NotTaken) if stopped => Err(self.stopped_before()),
            other => Err(refused(&other)),
        }
    }

    async fn focus(&self, cx: &mut AsyncApp) -> Result<(), ControlError> {
        if self.forwarder.agent_stopped() {
            return Err(self.stopped_before());
        }
        let stop_check = self.forwarder.clone();
        let item = ax::Sendable(self.element.clone());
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
        self.written(focused, |answer| match answer {
            Some(ax::Action::Unsure(err)) => ControlError::failed(format!(
                "the focus write may have taken effect, but macOS could not confirm it ({err:?}); take a screenshot before retrying"
            )),
            _ => ControlError::failed("the element cannot take focus"),
        })
    }

    /// `increment` and `decrement`, with no fallback click.
    async fn step(&self, cx: &mut AsyncApp) -> Result<(), ControlError> {
        if self.forwarder.agent_stopped() {
            return Err(self.stopped_before());
        }
        let name = if self.action == "increment" {
            "AXIncrement"
        } else {
            "AXDecrement"
        };
        let stop_check = self.forwarder.clone();
        let item = ax::Sendable(self.element.clone());
        let answer = off(cx, move || {
            if stop_check.agent_stopped() {
                return None;
            }
            ax::action_result_if(item.get(), name, || !stop_check.agent_stopped())
        })
        .await;
        self.written(answer, |_| {
            ControlError::failed(format!(
                "Accessibility did not confirm {}. The control may not support it, or the app may have acted before its response timed out. Inspect the current value before retrying; no fallback click was sent.",
                self.action
            ))
        })
    }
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

/// `act_on_element`'s press on an element that lists no `AXPress` (#219).
const UNLISTED_PRESS_NOTE: &str = "The element lists no accessibility press, as a page element in Dia doesn't, so the press went in as a background click at its center. Take a screenshot to see what it did.";

/// What an agent hears after pressing a menu item of an app built on VS
/// Code, such as Cursor: with the terminal focused, Edit > Find opened the
/// terminal's find box (`cargo e2e cursormenu`).
pub(in crate::control::agent) const VS_CODE_MENU_NOTE: &str = "This app is built on VS Code. It ran this menu item as the item's keyboard shortcut in whatever has focus, not as the menu's own command, because Electron reports a menu item pressed through accessibility as its shortcut. With the terminal, a panel or an input box focused, the result can differ: Edit > Find opened the terminal's find box. Check the window. To run the command itself, open the Command Palette with key cmd+shift+p, type the command's name and press Return.";

/// What an agent hears after pressing an Electron app's menu item.
pub(in crate::control::agent) const ELECTRON_MENU_NOTE: &str = "This is an Electron app. Electron reports a menu item pressed through accessibility to the app as its keyboard shortcut (event.triggeredByAccelerator is true), and some apps ignore shortcuts while a text field has focus. If the window shows no change, press the item again with real_input: true: once the user allows it, Agent Screen chooses it with a real click on the display's menu bar. Or move focus out of the text field, with a click on an empty part of the window, then press it again.";
