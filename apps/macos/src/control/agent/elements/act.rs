//! Executes Accessibility and pointer actions on a resolved element.

use super::super::input::keyboard::app_busy;
use super::super::input::mouse::prepare_error;
use super::super::input::{show_pointer, stopped_input};
use super::insert_text;
use super::stale::Gate;
use super::values_adapter::AxValues;
use super::{element_center, unreachable_center};
use crate::control::server::ControlError;
use crate::control::{off, shared_app};
use crate::core::Core;
use crate::mac::input::{Button, Forwarder, PrepareError};
use crate::mac::{ax, cg};
use crate::model::{DisplayId, WindowTarget};
use crate::numbers::Sent;
use agent_screen_model::shared_app::{Center, ClickEnd, ElementPress, Front, element_press};
use gpui::{AsyncApp, Entity};
use std::time::Instant;

#[test]
fn a_covering_window_during_release_blocks_the_element_click() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    futures::executor::block_on(async {
        let forwarder = Forwarder::for_display(81);
        let host = Arc::new(AtomicU32::new(7));
        let changed = host.clone();
        let (resume, wait) = std::sync::mpsc::channel();
        forwarder.after(move || {
            wait.recv().unwrap();
            changed.store(12, Ordering::Release);
        });
        let mut click = std::pin::pin!(resolve_click(&forwarder, async {
            let at = Center::of(true, Some(host.load(Ordering::Acquire)), &[7]);
            Ok((at, Some(())))
        }));
        assert!(futures::poll!(&mut click).is_pending());
        resume.send(()).unwrap();
        assert!(matches!(click.await, Err(PrepareError::Guard(_))));
    });
}

#[test]
fn handback_during_release_cancels_element_lookup() {
    use agent_screen_model::takeover_end::Takeover;

    futures::executor::block_on(async {
        let forwarder = Forwarder::for_display(82);
        let (resume, wait) = std::sync::mpsc::channel();
        forwarder.after(move || wait.recv().unwrap());
        let mut click = std::pin::pin!(resolve_click::<()>(&forwarder, async {
            panic!("a cancelled click must not resolve the element")
        }));
        assert!(futures::poll!(&mut click).is_pending());
        forwarder.takeover(Takeover { on: true, epoch: 1 });
        forwarder.takeover(Takeover {
            on: false,
            epoch: 2,
        });
        resume.send(()).unwrap();
        assert!(matches!(click.await, Err(PrepareError::Takeover)));
    });
}

/// Wait for the previous up before reading the element's live frame and host.
async fn resolve_click<T>(
    forwarder: &Forwarder,
    resolve: impl Future<Output = Result<(Center, Option<T>), ControlError>>,
) -> Result<T, PrepareError<ControlError>> {
    let epoch = forwarder.takeover_epoch();
    forwarder.prepare_click(false).await?;
    let resolved = resolve.await;
    if forwarder.agent_stopped() || forwarder.takeover_epoch() != epoch {
        return Err(PrepareError::Takeover);
    }
    let (at, target) = resolved.map_err(PrepareError::Guard)?;
    match (at, target) {
        (Center::Window, Some(target)) => Ok(target),
        _ => Err(PrepareError::Guard(ControlError::failed(
            unreachable_center(at),
        ))),
    }
}

#[test]
fn a_press_the_app_refused_leaves_its_element_fit_for_the_queue() {
    use crate::numbers::{Stale, Traffic};
    use objc2_application_services::AXError;

    let after = |answer| {
        let (mut numbers, asked) = ax::chat_field(&Traffic::default());
        let ran = counted(answer, || numbers.sent(Sent::Navigate));
        (ran, asked.stamp().still())
    };
    for unsent in [None, Some(ax::Action::NotTaken)] {
        assert_eq!(after(unsent), (false, Ok(())));
    }
    let unsure = ax::Action::Unsure(AXError::CannotComplete);
    for sent in [ax::Action::Done, unsure] {
        assert_eq!(after(Some(sent)), (true, Err(Stale::Input)));
    }
}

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
    gate: &Gate,
    value: Option<String>,
    cx: &mut AsyncApp,
) -> Result<Option<String>, ControlError> {
    let bounds = cg::display_bounds(id);
    let element = gate.named().element();
    let mut act = Act {
        core,
        id,
        window,
        action,
        opens_menu,
        gate,
        element,
        forwarder: gate.forwarder().clone(),
        center: None,
    };
    if act.forwarder.agent_stopped() {
        return Err(act.stopped_before());
    }
    // AX actions may show the pointer before a fallback click. A posted
    // click always resolves its own center after waiting for release.
    if !matches!(action, "click" | "double_click" | "right_click") {
        let element = ax::Sendable(element.clone());
        let frame = cx
            .background_executor()
            .spawn(async move { ax::frame(element.get()) })
            .await;
        act.center = frame.map(|f| f.mid()).filter(|c| bounds.contains(*c));
    }
    if act.forwarder.agent_stopped() {
        return Err(act.stopped_before());
    }
    let mut note = None;
    match action {
        "press" => note = act.press(cx).await?,
        "click" => act.click(Button::Left, 1, cx).await?,
        "double_click" => act.click(Button::Left, 2, cx).await?,
        "right_click" => act.click(Button::Right, 1, cx).await?,
        "show_menu" => {
            if !act.perform("AXShowMenu", cx).await? {
                act.click(Button::Right, 1, cx).await?;
            }
        }
        "focus" => act.focus(cx).await?,
        "set_value" => {
            let value =
                value.ok_or_else(|| ControlError::invalid("value is required for set_value"))?;
            let mut access = AxValues {
                secure: false,
                started: Instant::now(),
                ran: false,
                left: false,
                core,
                element,
                window,
                gate,
                forwarder: act.forwarder.clone(),
                bounds,
                id,
                cx,
            };
            let set = crate::control::values::set_value(&mut access, id, &value).await;
            let ran = access.ran && !access.left;
            act.edited(ran, cx).await;
            gate.check()?;
            note = set?;
        }
        "insert_text" => {
            let value =
                value.ok_or_else(|| ControlError::invalid("value is required for insert_text"))?;
            // Replacing the selection through accessibility is a paste that
            // needs no focus and no pasteboard.
            let last_look = gate.clone();
            let attempt = off(cx, move || insert_text::attempt_insert(&last_look, &value)).await;
            let ran = matches!(attempt, insert_text::InsertAttempt::Polled(_));
            act.edited(ran, cx).await;
            gate.check()?;
            insert_text::insert_verdict(&attempt, gate, id)?;
        }
        "increment" | "decrement" => {
            act.step(cx).await?;
        }
        "scroll_into_view" => {
            let scrolled = act.perform("AXScrollToVisible", cx).await;
            if !scrolled? {
                return Err(ControlError::failed("the element cannot scroll into view"));
            }
        }
        other => return Err(ControlError::invalid(format!("unknown action {other}"))),
    }
    Ok(note)
}

struct Act<'a> {
    core: &'a Entity<Core>,
    id: DisplayId,
    window: WindowTarget,
    action: &'a str,
    opens_menu: bool,
    /// Asked as each input goes out.
    gate: &'a Gate,
    element: &'a ax::Element,
    forwarder: Forwarder,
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

    /// The action went out through accessibility, or may have.
    fn sent(&self, cx: &mut AsyncApp) {
        if let Some(what) = Sent::of_action(self.action, self.gate.named().stamp().face(), None) {
            self.core
                .update(cx, |c, _| c.note_sent(self.id, what, None));
        }
    }

    /// An edit is over, and changed the window's title only if it `ran`, or
    /// may have: another title otherwise names another view.
    async fn edited(&self, ran: bool, cx: &mut AsyncApp) {
        if !ran {
            return;
        }
        let window = self.window;
        let title = off(cx, move || ax::window_title(window)).await;
        self.core.update(cx, |c, _| {
            c.numbers(self.id, window.window_id)
                .edited(title.as_deref());
        });
    }

    /// Whether the app took the action, or may have. Only then it counts as
    /// sent.
    async fn perform(&self, name: &'static str, cx: &mut AsyncApp) -> Result<bool, ControlError> {
        if self.gate.taken() {
            return Err(self.stopped_before());
        }
        if let Some(c) = self.center {
            show_pointer(self.core, self.id, c, true, cx);
        }
        let gate = self.gate.clone();
        let pid = self.window.pid;
        let opens_menu = self.opens_menu;
        let item = ax::Sendable(self.element.clone());
        let answer = off(cx, move || {
            if gate.taken() {
                return None;
            }
            ax::action_result_if(item.get(), name, || {
                let open = gate.open();
                if opens_menu && open {
                    crate::mac::menu_guard::before_menu(pid);
                }
                open && !gate.taken()
            })
        })
        .await;
        let done = counted(answer, || self.sent(cx));
        self.gate.check()?;
        if self.gate.taken() {
            return Err(if done {
                self.stopped_after()
            } else {
                self.stopped_before()
            });
        }
        Ok(done)
    }

    async fn click(
        &self,
        button: Button,
        count: i64,
        cx: &mut AsyncApp,
    ) -> Result<(), ControlError> {
        let (id, forwarder) = (self.id, &self.forwarder);
        if self.gate.taken() {
            return Err(stopped_input(id, "the click", false));
        }
        let (c, own) = resolve_click(forwarder, async {
            let window = self.window;
            let gate = self.gate.clone();
            off(cx, move || {
                gate.open();
                gate.check()
            })
            .await?;
            let item = ax::Sendable(self.element.clone());
            let frame = off(cx, move || ax::frame(item.get())).await;
            let bounds = cg::display_bounds(id);
            let center = frame.map(|f| f.mid()).filter(|c| bounds.contains(*c));
            let (at, own) = element_center(self.element, window, center, cx).await;
            Ok((at, center.map(|point| (point, own))))
        })
        .await
        .map_err(|error| prepare_error(self.core, error, cx))?;
        shared_app::posted_press_allowed(c, "click", cx).await?;
        if self.gate.taken() {
            return Err(stopped_input(id, "the click", false));
        }
        show_pointer(self.core, id, c, true, cx);
        let clicked = forwarder
            .click_in(
                c,
                button,
                count,
                crate::keychord::Modifiers::default(),
                Some(own),
                true,
                None,
                Some(self.gate.at(c).admit()),
            )
            .await;
        if let Some(hit) = clicked.hit {
            self.core.update(cx, |core, _| {
                core.note_sent(id, Sent::Click(c), Some(hit.window_id));
            });
        }
        if clicked.stopped {
            return Err(stopped_input(id, "the click", clicked.hit.is_some()));
        }
        if clicked.hit.is_none() {
            self.gate.check()?;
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
            ClickEnd::Sent => Ok(()),
            ClickEnd::Nothing => Err(ControlError::failed(
                "the click did not reach the element's window. Take a screenshot and get_window_state before you retry",
            )),
        }
    }

    async fn press(&self, cx: &mut AsyncApp) -> Result<Option<String>, ControlError> {
        let window = self.window;
        // Dia answers AXPress with success on an element that lists
        // none and does nothing (#219): such a press is a click.
        let item = ax::Sendable(self.element.clone());
        let listed = off(cx, move || {
            ax::actions(item.get()).iter().any(|a| a == "AXPress")
        })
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
                    self.click(Button::Left, 1, cx).await?;
                }
                Ok(None)
            }
            ElementPress::PostedClick => {
                self.click(Button::Left, 1, cx).await?;
                Ok(Some(UNLISTED_PRESS_NOTE.to_string()))
            }
            ElementPress::WaitForFront => Err(shared_app::unlisted_press(window, cx).await),
            ElementPress::Refuse(at) => Err(ControlError::failed(format!(
                "the element lists no accessibility press, so it takes a click at its center, and nothing was sent: {}.",
                unreachable_center(at)
            ))),
        }
    }

    fn written(
        &self,
        answer: Option<ax::Action>,
        refused: impl FnOnce(&Option<ax::Action>) -> ControlError,
    ) -> Result<(), ControlError> {
        self.gate.check()?;
        let stopped = self.gate.taken();
        match answer {
            Some(ax::Action::Done) if !stopped => Ok(()),
            Some(ax::Action::Done) => Err(self.stopped_after()),
            Some(ax::Action::Unsure(_)) if stopped => Err(self.stopped_after()),
            None | Some(ax::Action::NotTaken) if stopped => Err(self.stopped_before()),
            other => Err(refused(&other)),
        }
    }

    async fn focus(&self, cx: &mut AsyncApp) -> Result<(), ControlError> {
        if self.gate.taken() {
            return Err(self.stopped_before());
        }
        let gate = self.gate.clone();
        let item = ax::Sendable(self.element.clone());
        let focused = off(cx, move || {
            if gate.taken() {
                return None;
            }
            ax::set_attribute_result_if(
                item.get(),
                "AXFocused",
                objc2_core_foundation::CFBoolean::new(true),
                || gate.open(),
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

    async fn step(&self, cx: &mut AsyncApp) -> Result<(), ControlError> {
        if self.gate.taken() {
            return Err(self.stopped_before());
        }
        let name = if self.action == "increment" {
            "AXIncrement"
        } else {
            "AXDecrement"
        };
        let gate = self.gate.clone();
        let item = ax::Sendable(self.element.clone());
        let answer = off(cx, move || {
            if gate.taken() {
                return None;
            }
            ax::action_result_if(item.get(), name, || gate.open())
        })
        .await;
        let ran = matches!(answer, Some(ax::Action::Done | ax::Action::Unsure(_)));
        self.edited(ran, cx).await;
        self.written(answer, |_| {
            ControlError::failed(format!(
                "Accessibility did not confirm {}. The control may not support it, or the app may have acted before its response timed out. Inspect the current value before retrying; no fallback click was sent.",
                self.action
            ))
        })
    }
}

/// Whether an accessibility action ran, or may have, which `sent` then
/// counts. A click that stands in for one the element didn't take counts
/// for itself, and may never go out.
fn counted(answer: Option<ax::Action>, sent: impl FnOnce()) -> bool {
    let ran = matches!(answer, Some(ax::Action::Done | ax::Action::Unsure(_)));
    if ran {
        sent();
    }
    ran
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
    if ax::in_window(element, fallback, false) {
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

/// Read a menu bar title's items off the main thread, number them onto the
/// window's element map, and preserve menu completeness metadata on the wire.
pub(super) async fn menu_bar_items(
    core: &Entity<Core>,
    id: DisplayId,
    target: WindowTarget,
    element: &ax::Element,
    cx: &mut AsyncApp,
) -> Option<serde_json::Value> {
    let epoch = core.update(cx, |c, _| c.numbers(id, target.window_id).epoch());
    let item = ax::Sendable(element.clone());
    let mut menu = cx
        .background_executor()
        .spawn(async move { ax::menu_items(item.get(), 0) })
        .await?;
    let tree = core.update(cx, |c, _| {
        let numbers = c.numbers(id, target.window_id);
        let given = numbers.extend(std::mem::take(&mut menu.elements));
        numbers.saw(&menu.shown(&given), None, epoch);
        crate::numbers::relabel(&menu.tree, &given)
    });
    let mut out =
        serde_json::json!({ "menu": tree, "truncated": menu.completeness.is_truncated() });
    let reasons = menu.completeness.wire_tags();
    if !reasons.is_empty() {
        out["truncationReasons"] = serde_json::json!(reasons);
    }
    Some(out)
}
