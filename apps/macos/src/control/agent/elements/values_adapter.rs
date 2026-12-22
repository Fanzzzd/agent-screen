//! Adapts macOS Accessibility and input to element value operations.

use super::super::input::keyboard::app_busy;
use super::act::popup_window;
use super::stale::Gate;
use crate::control::server::ControlError;
use crate::control::{off, shared_app};
use crate::core::Core;
use crate::mac::{app, ax, cg, devtools};
use crate::model::{DisplayId, Rect, WindowTarget};
use agent_screen_model::shared_app::Front;
use gpui::{AsyncApp, Entity};
use std::time::{Duration, Instant};

/// `set_value`'s AX and input calls on one element, each off the main
/// thread, as an app may take up to the 1 s timeout to answer.
pub(in crate::control::agent) struct AxValues<'a> {
    /// Whether the element is a password field (by role or subrole), known once
    /// `role` ran.
    pub(super) secure: bool,
    pub(super) started: Instant,
    /// Whether any of the edit reached the app, or may have.
    pub(super) ran: bool,
    /// Whether the element may show another view since the edit.
    pub(super) left: bool,
    pub(super) core: &'a Entity<Core>,
    pub(super) element: &'a ax::Element,
    pub(super) window: WindowTarget,
    pub(super) gate: &'a Gate,
    pub(super) forwarder: crate::mac::input::Forwarder,
    pub(super) bounds: Rect,
    pub(super) id: DisplayId,
    pub(super) cx: &'a mut AsyncApp,
}

impl crate::control::values::ValueAccess for AxValues<'_> {
    async fn role(&mut self) -> (Option<String>, Option<String>) {
        let item = ax::Sendable(self.element.clone());
        let (role, subrole, secure) = off(self.cx, move || {
            let role = ax::string_attribute(item.get(), "AXRole");
            let subrole = ax::string_attribute(item.get(), "AXSubrole");
            let secure = agent_screen_model::direct_input::is_secure_field(
                role.as_deref(),
                subrole.as_deref(),
            );
            (role, subrole, secure)
        })
        .await;
        self.secure = secure;
        (role, subrole)
    }

    fn now(&self) -> Duration {
        self.started.elapsed()
    }

    fn is_secure(&self) -> bool {
        self.secure
    }

    fn stopped(&self) -> bool {
        self.gate.taken()
    }

    async fn popup_facts(&mut self) -> crate::control::values::PopupFacts {
        let item = ax::Sendable(self.element.clone());
        let win_pid = self.window.pid;
        let mut facts = off(self.cx, move || {
            let elem_pid = ax::pid_of(item.get());
            crate::control::values::PopupFacts {
                in_web_page: ax::in_web_area(item.get()),
                engine: elem_pid
                    .and_then(devtools::engine)
                    .or_else(|| devtools::engine(win_pid)),
                cocoa: elem_pid
                    .and_then(app::is_cocoa)
                    .or_else(|| app::is_cocoa(win_pid)),
                posts: true,
                shared: false,
                holds_menu: false,
            }
        })
        .await;
        // Only a select in a Chromium page reads these (`web_select`): a
        // native pop-up button gets no extra accessibility reads, as its
        // children or its app's focus, before its keys, which must keep
        // type-ahead's cadence.
        if facts.in_web_page == Some(true)
            && facts.engine == Some(agent_screen_model::devtools::Engine::Chromium)
        {
            // Whether keys typed into a select without the pipe reach the
            // agent's window only (#110).
            let (front, _) = shared_app::front(self.window, self.cx).await;
            let user_window =
                front == Front::FocusUnknown && shared_app::user_window(win_pid, self.cx).await;
            let item = ax::Sendable(self.element.clone());
            facts.posts = front.posts();
            facts.shared = front.shared(user_window);
            facts.holds_menu = off(self.cx, move || {
                crate::mac::shared_app::holds_menu(item.get())
            })
            .await;
        }
        facts
    }

    async fn choose_in_page(&mut self, title: &str, shown: &str) -> devtools::SelectChoice {
        use devtools::SelectChoice;
        let item = ax::Sendable(self.element.clone());
        let fallback = self.window;
        let title = title.to_owned();
        let shown = shown.to_owned();
        let gate = self.gate.clone();
        let within = self.bounds;
        let chosen = off(self.cx, move || {
            let Some(target) = popup_window(item.get(), fallback) else {
                return SelectChoice::Unpiped;
            };
            let (Some(bounds), Some(frame)) =
                (cg::window_bounds(target.window_id), ax::frame(item.get()))
            else {
                return SelectChoice::Unpiped;
            };
            let at = frame.mid();
            if !within.contains(at) {
                return SelectChoice::Unpiped;
            }
            devtools::choose_option(target, bounds, at, &title, &shown, || !gate.at(at).open())
        })
        .await;
        self.ran |= matches!(chosen, SelectChoice::Chosen | SelectChoice::Unknown(_));
        chosen
    }

    async fn type_popup(&mut self, keys: &str) -> crate::control::values::Typed {
        use crate::control::values::Typed;
        use crate::mac::input::PopupTyped;
        let id = self.id;
        let fallback = self.window;
        let item = ax::Sendable(self.element.clone());
        let Some(target) = off(self.cx, move || popup_window(item.get(), fallback)).await else {
            return Typed::NotSent(ControlError::failed(
                "Accessibility names no window for the pop-up button, so nothing was typed. Refresh get_window_state and retry",
            ));
        };
        let typed = self
            .forwarder
            .choose_closed_popup(
                target,
                ax::Sendable(self.element.clone()),
                keys.to_owned(),
                self.bounds,
                self.gate.admit(),
            )
            .await;
        self.ran |= match &typed {
            PopupTyped::Typed => true,
            PopupTyped::Stopped(done)
            | PopupTyped::Interrupted(done)
            | PopupTyped::Regate(done)
            | PopupTyped::Unbuilt(done)
            | PopupTyped::Slow(done) => *done > 0,
            PopupTyped::Gone
            | PopupTyped::Unfocused
            | PopupTyped::Spaced
            | PopupTyped::Busy
            | PopupTyped::Refused => false,
        };
        match typed {
            PopupTyped::Typed => Typed::All,
            PopupTyped::Stopped(done) => Typed::Stopped(done),
            PopupTyped::Interrupted(done) => Typed::Interrupted(done),
            PopupTyped::Regate(done) => Typed::Fronted(done),
            PopupTyped::Unbuilt(done) => Typed::Unbuilt(done),
            PopupTyped::Slow(done) => Typed::Slow(done),
            PopupTyped::Gone => Typed::NotSent(ControlError::failed(format!(
                "the pop-up button's window is no longer on display {id}, so nothing was typed. Call list_windows"
            ))),
            PopupTyped::Unfocused => Typed::NotSent(ControlError::failed(
                "the pop-up button didn't become its app's focused element, so keys could have gone to another control. Nothing was typed and no menu was opened. Refresh get_window_state and retry, or call request_help",
            )),
            PopupTyped::Spaced => Typed::NotSent(ControlError::invalid(
                "Agent Screen never types a space into a closed pop-up. Nothing was sent",
            )),
            PopupTyped::Busy => Typed::NotSent(
                app_busy(self.core, &self.forwarder, self.cx)
                    .await
                    .unwrap_or_else(|| ControlError::failed("nothing was typed; retry")),
            ),
            PopupTyped::Refused => {
                // Busy first: `take_refused` runs a forwarder job, which
                // clears it.
                if let Some(busy) = app_busy(self.core, &self.forwarder, self.cx).await {
                    return Typed::NotSent(busy);
                }
                let app = self
                    .forwarder
                    .take_refused()
                    .await
                    .map(|r| r.app)
                    .unwrap_or_else(|| "the app".into());
                Typed::NotSent(ControlError::failed(format!(
                    "{app}'s focused window is not on an Agent Display, so keys for the pop-up button could reach the user's window instead of yours on display {id}. Nothing was typed and no menu was opened. Click inside your window once and retry"
                )))
            }
        }
    }

    async fn set(&mut self, value: &str) -> crate::control::values::Set {
        use crate::control::values::Set;
        let item = ax::Sendable(self.element.clone());
        let value = value.to_owned();
        let gate = self.gate.clone();
        let set = off(self.cx, move || {
            if gate.taken() {
                return Set::Stopped;
            }
            if !ax::settable(item.get(), "AXValue") {
                return Set::NotSettable;
            }
            match ax::set_attribute_result_if(
                item.get(),
                "AXValue",
                &objc2_core_foundation::CFString::from_str(&value),
                || gate.open(),
            ) {
                Some(ax::Action::Done) => {
                    gate.wrote();
                    Set::Sent
                }
                Some(ax::Action::NotTaken) => Set::Refused,
                Some(ax::Action::Unsure(_)) => Set::Uncertain,
                None => Set::Stopped,
            }
        })
        .await;
        self.ran |= matches!(set, Set::Sent | Set::Uncertain);
        set
    }

    async fn read(&mut self) -> Option<String> {
        let item = ax::Sendable(self.element.clone());
        off(self.cx, move || ax::string_attribute(item.get(), "AXValue")).await
    }

    async fn read_until(&mut self, deadline: Duration) -> ax::StringRead {
        if self.stopped() {
            return ax::StringRead::Unavailable;
        }
        let read_deadline = self.started + deadline;
        let Some(remaining) = read_deadline.checked_duration_since(Instant::now()) else {
            return ax::StringRead::Unavailable;
        };
        if remaining < ax::MIN_READ_TIMEOUT {
            return ax::StringRead::Unavailable;
        }
        let item = ax::Sendable(self.element.clone());
        let forwarder = self.forwarder.clone();
        let mut read = Box::pin(off(self.cx, move || {
            if forwarder.agent_stopped() {
                return ax::StringRead::Unavailable;
            }
            ax::try_string_attribute_until(item.get(), "AXValue", read_deadline)
        }));
        // Keep ONE AX read in flight up to the full remaining settle budget,
        // waking on a high-priority GCD timer every `READ_SLICE` to check
        // Takeover and the overall deadline without cancelling a >100 ms read.
        loop {
            if self.stopped() {
                return ax::StringRead::Unavailable;
            }
            let Some(left) = read_deadline.checked_duration_since(Instant::now()) else {
                return ax::StringRead::Unavailable;
            };
            let timer = gcd_timer(left.min(crate::control::values::READ_SLICE));
            match futures::future::select(read.as_mut(), std::pin::pin!(timer)).await {
                futures::future::Either::Left((value, _)) => {
                    if self.stopped() || Instant::now() >= read_deadline {
                        return ax::StringRead::Unavailable;
                    }
                    return value;
                }
                futures::future::Either::Right(((), _)) => {}
            }
        }
    }

    async fn confirm(&mut self) -> crate::control::values::Confirm {
        use crate::control::values::Confirm;
        let item = ax::Sendable(self.element.clone());
        let gate = self.gate.clone();
        let confirm = off(self.cx, move || {
            if gate.taken() {
                return Confirm::Stopped;
            }
            if !ax::actions(item.get()).iter().any(|a| a == "AXConfirm") {
                return Confirm::Unsupported;
            }
            match ax::try_action_if(item.get(), "AXConfirm", || gate.still_edits()) {
                Some(true) => Confirm::Done,
                Some(false) => Confirm::Refused,
                None if gate.taken() => Confirm::Stopped,
                None => Confirm::OtherView,
            }
        })
        .await;
        self.left = confirm == Confirm::OtherView;
        confirm
    }

    async fn pause(&mut self, duration: Duration) {
        gcd_timer(duration).await;
    }
}

/// Schedule a timer on macOS's high-priority global GCD queue, independent of
/// GPUI's background executor queue.
async fn gcd_timer(delay: Duration) {
    use dispatch2::{
        DispatchQueue, DispatchQueueGlobalPriority, DispatchTime, GlobalQueueIdentifier,
    };
    let (tx, rx) = futures::channel::oneshot::channel::<()>();
    let when = DispatchTime::try_from(delay).unwrap_or(DispatchTime::NOW);
    let queue = DispatchQueue::global_queue(GlobalQueueIdentifier::Priority(
        DispatchQueueGlobalPriority::High,
    ));
    if let Err(e) = queue.after(when, move || {
        // The waiter already left when this send fails.
        tx.send(()).ok();
    }) {
        tracing::warn!("control: couldn't schedule the GCD timer: {e:?}");
    }
    // A dropped sender means the timer never ran; either way the wait is over.
    rx.await.ok();
}
