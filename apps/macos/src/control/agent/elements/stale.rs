//! Resolves the number an agent uses to the element it saw under it.

use crate::control::off;
use crate::control::server::ControlError;
use crate::core::Core;
use crate::mac::ax::{self, Unfit};
use crate::mac::input::{Admit, Forwarder};
use crate::model::{DisplayId, WindowTarget};
use crate::numbers::{Delivery, Numbers, Sent, Stale, Traffic};
use gpui::{AsyncApp, Entity};
use parking_lot::Mutex;
use std::sync::Arc;

const UNANSWERED: &str = "the app didn't answer accessibility in time; it may be busy. Nothing was done; try again shortly";

/// Look up a numbered element without clamping negative indices onto element `0`.
pub(in crate::control::agent) fn lookup_numbered<T: Clone + Eq + std::hash::Hash>(
    numbers: &Numbers<T>,
    index: i64,
) -> (Option<(usize, T)>, bool) {
    usize::try_from(index).ok().map_or((None, false), |n| {
        (numbers.get(n).map(|e| (n, e.clone())), numbers.issued(n))
    })
}

/// The element under a number, if it still is what the agent saw there.
pub(super) async fn numbered_element(
    core: &Entity<Core>,
    id: DisplayId,
    target: WindowTarget,
    index: i64,
    cx: &mut AsyncApp,
) -> Result<ax::Named, ControlError> {
    let found = core.read_with(cx, |c, _| {
        c.elements
            .get(&(id, target.window_id))
            .filter(|n| n.issued(0))
            .map(|n| {
                let (found, issued) = lookup_numbered(n, index);
                let stamp = found.as_ref().and_then(|(n2, _)| n.stamp(*n2)).cloned();
                (found, stamp, issued)
            })
    });
    let (number, element, stamp) = match found {
        None => {
            return Err(ControlError::invalid(
                "call get_window_state for this window first",
            ));
        }
        Some((None, _, true)) => return Err(gone(index)),
        Some((None, _, false)) => {
            return Err(ControlError::not_found(format!(
                "no element {index}; call get_window_state again"
            )));
        }
        Some((Some((number, _)), None, _)) => return Err(stale(number, Stale::Unseen)),
        Some((Some((number, element)), Some(stamp), _)) => (number, element, stamp),
    };
    let named = ax::Named::new(number, element, target, stamp);
    let asked = named.clone();
    let look = move || {
        let says = asked.says();
        let found = match ax::belongs(asked.element(), target, true) {
            ax::Belongs::Here(_) if ax::left_page(asked.element(), target) => ax::Belongs::Gone,
            found => found,
        };
        (found, says)
    };
    let (found, says) = off(cx, look).await;
    let live = match found {
        ax::Belongs::Here(_) if !says => return Err(stale(number, Stale::Face)),
        ax::Belongs::Here(live) => live,
        found => {
            return Err(named
                .judge(found)
                .map_or_else(|why| unfit(number, why), |_| gone(number)));
        }
    };
    // Through the window's numbers, which learn its title from it.
    core.update(cx, |c, _| {
        c.numbers(id, target.window_id)
            .check(number, &live.face, live.title.as_deref())
    })
    .map_err(|why| stale(number, why))?;
    Ok(named)
}

/// The last look at a numbered element, taken where its action goes out:
/// after every wait for a release, an App Turn or the user. It says no once
/// the element may show another view, and once the user took over, even
/// when they handed the display back since.
#[derive(Clone)]
pub(in crate::control::agent) struct Gate {
    named: ax::Named,
    /// Where a click goes out.
    at: Option<(f64, f64)>,
    display: DisplayId,
    action: Arc<str>,
    forwarder: Forwarder,
    epoch: u64,
    traffic: Traffic,
    /// From the look that let navigating input out until the call is over.
    going: Arc<Mutex<Option<Delivery>>>,
    refused: Arc<Mutex<Option<ControlError>>>,
    /// The element as the action's own edit left it.
    edited: Arc<Mutex<Option<ax::Named>>>,
}

impl Gate {
    /// `epoch` is the forwarder's Takeover epoch as the call began.
    pub(in crate::control::agent) fn new(
        named: ax::Named,
        display: DisplayId,
        action: &str,
        forwarder: Forwarder,
        epoch: u64,
        traffic: Traffic,
    ) -> Self {
        Self {
            named,
            at: None,
            display,
            action: action.into(),
            forwarder,
            epoch,
            traffic,
            going: Arc::default(),
            refused: Arc::default(),
            edited: Arc::default(),
        }
    }

    pub(in crate::control::agent) fn forwarder(&self) -> &Forwarder {
        &self.forwarder
    }

    pub(in crate::control::agent) fn named(&self) -> &ax::Named {
        &self.named
    }

    /// The same gate for a click at `at`, which the element must still hold.
    pub(in crate::control::agent) fn at(&self, at: (f64, f64)) -> Self {
        Self {
            at: Some(at),
            ..self.clone()
        }
    }

    /// Whether the action may go out now. Asks the app, off the main thread.
    pub(in crate::control::agent) fn open(&self) -> bool {
        self.open_if(|| self.named.look(self.at).map(|_| ()))
    }

    /// As [`Self::open`], for an action that gives the element focus: not
    /// while the user works in another window of its app.
    pub(in crate::control::agent) fn focuses(&self) -> bool {
        self.open() && crate::mac::shared_app::posts_to(self.named.window()) && !self.taken()
    }

    /// Whether the user took over since the call began, even when they
    /// handed the display back since.
    pub(in crate::control::agent) fn taken(&self) -> bool {
        self.forwarder.agent_stopped() || self.forwarder.takeover_epoch() != self.epoch
    }

    fn navigates(&self) -> bool {
        let face = self.named.stamp().face();
        let sent = Sent::of_action(&self.action, face, None);
        self.at.is_some() || sent == Some(Sent::Navigate)
    }

    fn open_if(&self, look: impl FnOnce() -> Result<(), Unfit>) -> bool {
        self.going.lock().take();
        let why = if self.taken() {
            Some(self.taken_over())
        } else {
            match look() {
                Err(why) => Some(unfit(self.named.number(), why)),
                Ok(()) => self.taken().then(|| self.taken_over()),
            }
        };
        let open = why.is_none();
        if open && self.navigates() {
            *self.going.lock() = Some(self.traffic.begin());
        }
        *self.refused.lock() = why;
        open
    }

    /// The app just took the action's edit, and confirmed it. Asks the app
    /// for the title that the edit left. One read any later, or after a
    /// write that may still run, can be another view's.
    pub(in crate::control::agent) fn wrote(&self) {
        *self.edited.lock() = Some(self.named.edited());
    }

    /// The edit is over: the numbers of its view keep to the title it left.
    pub(in crate::control::agent) fn settled<E: Clone + Eq + std::hash::Hash>(
        &self,
        numbers: &mut Numbers<E>,
    ) {
        if let Some(after) = &*self.edited.lock() {
            numbers.edited(after.stamp());
        }
    }

    /// Whether the edit that went in may be confirmed now: the element
    /// still shows the view it was in right after. Asks the app.
    pub(in crate::control::agent) fn still_edits(&self) -> bool {
        let named = &self.named;
        self.still_edits_in(ax::belongs(named.element(), named.window(), true))
    }

    fn still_edits_in(&self, found: ax::Belongs) -> bool {
        let edited = self.edited.lock().clone();
        let named = edited.as_ref().unwrap_or(&self.named);
        named.judge(found).is_ok() && !self.taken()
    }

    pub(in crate::control::agent) fn admit(&self) -> Admit {
        let gate = self.clone();
        Box::new(move || gate.open())
    }

    /// Why the last look held the action back, if it did: nothing went out.
    pub(in crate::control::agent) fn refused(&self) -> Option<ControlError> {
        self.refused.lock().clone()
    }

    pub(in crate::control::agent) fn check(&self) -> Result<(), ControlError> {
        self.refused().map_or(Ok(()), Err)
    }

    fn taken_over(&self) -> ControlError {
        ControlError::takeover(format!(
            "the user took over display {} during {}, and nothing was sent. Call wait_for_control to wait until they hand it back.",
            self.display, self.action
        ))
        .with_sent(false)
    }
}

pub(in crate::control::agent) fn unfit(number: usize, why: Unfit) -> ControlError {
    match why {
        Unfit::Stale(why) => stale(number, why),
        Unfit::Gone => gone(number).with_sent(false),
        Unfit::Moved => ControlError::with_code(
            "stale_element",
            format!(
                "element {number} moved away from the point while its click waited. Nothing was done. Call get_window_state again and use the numbers it gives."
            ),
        )
        .with_sent(false),
        Unfit::Unanswered => ControlError::failed(UNANSWERED).with_sent(false),
    }
}

/// A loan refused an action because its element was stale: nothing was sent.
pub(in crate::control::agent) fn stale_loan(message: impl Into<String>) -> ControlError {
    ControlError::with_code("stale_element", message).with_sent(false)
}

fn gone(number: impl std::fmt::Display) -> ControlError {
    ControlError::not_found(format!(
        "element {number} is no longer in this window, as when a dialog came up over it. Nothing was done; call get_window_state again"
    ))
}

pub(in crate::control::agent) fn stale(number: usize, why: Stale) -> ControlError {
    ControlError::with_code(
        "stale_element",
        format!(
            "element {number} may belong to another view: {}. Nothing was done. Call get_window_state again and use the numbers it gives.",
            why.reason()
        ),
    )
    .with_sent(false)
}

/// A number retained from this window, checked against its live AX parent
/// chain. Failure is an invalid root, never a claim that the window closed.
/// Reading below another view's element does no harm, so its view is not
/// checked.
pub(super) async fn read_root(
    core: &Entity<Core>,
    id: DisplayId,
    target: WindowTarget,
    root: Option<usize>,
    cx: &mut AsyncApp,
) -> Result<Option<ax::Sendable>, ax::SnapshotError> {
    let Some(number) = root else { return Ok(None) };
    let element = core
        .read_with(cx, |c, _| {
            let numbers = c.elements.get(&(id, target.window_id))?;
            numbers.get(number).cloned()
        })
        .ok_or(ax::SnapshotError::RootUnavailable)?;
    let retained = ax::Sendable(element.clone());
    off(cx, move || {
        ax::belongs(retained.get(), target, false).as_root()
    })
    .await?;
    Ok(Some(ax::Sendable(element)))
}

impl From<ax::SnapshotError> for ControlError {
    fn from(error: ax::SnapshotError) -> Self {
        Self::with_code(
            "tree_unavailable",
            match error {
                ax::SnapshotError::WindowUnavailable => {
                    "the app did not answer Accessibility in time; it may be busy. Try again shortly"
                }
                ax::SnapshotError::RootUnavailable => {
                    "the root element is not in this window; call get_window_state without root and with a small max_depth to find it"
                }
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mac::input::RunStop;
    use agent_screen_model::takeover_end::Takeover;
    use std::sync::atomic::Ordering;

    fn gate(display: DisplayId, action: &str) -> (Numbers<&'static str>, Gate) {
        let traffic = Traffic::default();
        let (numbers, named) = ax::chat_field(&traffic);
        let forwarder = Forwarder::for_display(display);
        let epoch = forwarder.takeover_epoch();
        let gate = Gate::new(named, display, action, forwarder, epoch, traffic);
        (numbers, gate)
    }

    /// The app still shows the same field under the same title.
    fn same_look(gate: &Gate) -> bool {
        gate.open_if(|| gate.named.judge(ax::chat_field_here()).map(|_| ()))
    }

    #[test]
    fn a_stale_element_says_nothing_was_sent() {
        for why in [Stale::Face, Stale::View, Stale::Input, Stale::Unseen] {
            let error = stale(4, why);
            assert_eq!(error.code, "stale_element");
            assert_eq!(error.sent, Some(false));
            assert!(error.message.starts_with("element 4 may belong"));
            assert!(error.message.contains(why.reason()));
            assert!(error.message.contains("get_window_state"));
        }
        assert_eq!(unfit(4, Unfit::Moved).code, "stale_element");
        for why in [Unfit::Gone, Unfit::Moved, Unfit::Unanswered] {
            assert_eq!(unfit(4, why).sent, Some(false), "{why:?}");
        }
    }

    #[test]
    fn navigation_while_an_action_waits_holds_it_back() {
        futures::executor::block_on(async {
            let (mut numbers, gate) = gate(83, "set_value");
            assert!(same_look(&gate));
            let (resume, wait) = std::sync::mpsc::channel();
            gate.forwarder.after(move || wait.recv().unwrap());
            let mut action = std::pin::pin!(async {
                gate.forwarder
                    .prepare_click::<ControlError>(false)
                    .await
                    .ok();
                same_look(&gate)
            });
            assert!(futures::poll!(&mut action).is_pending());
            numbers.sent(Sent::Navigate);
            resume.send(()).unwrap();
            assert!(!action.await);
            let error = gate.check().unwrap_err();
            assert_eq!((error.code, error.sent), ("stale_element", Some(false)));
        });
    }

    #[test]
    fn a_handback_while_an_action_waits_does_not_let_it_go_on() {
        let (_numbers, gate) = gate(84, "set_value");
        let takeover = |on, epoch| gate.forwarder.takeover(Takeover { on, epoch });
        takeover(true, 1);
        assert!(!same_look(&gate));
        assert_eq!(gate.check().unwrap_err().code, "takeover");
        takeover(false, 2);
        assert!(!same_look(&gate));
        let error = gate.check().unwrap_err();
        assert_eq!((error.code, error.sent), ("takeover", Some(false)));
    }

    #[test]
    fn a_takeover_while_the_app_is_asked_holds_the_action_back() {
        let (_numbers, gate) = gate(85, "set_value");
        assert!(!gate.open_if(|| {
            gate.forwarder.takeover(Takeover { on: true, epoch: 1 });
            Ok(())
        }));
    }

    #[test]
    fn nothing_acts_on_the_view_an_admitted_press_may_leave() {
        let (_numbers, press) = gate(87, "press");
        let other = press.named.clone();
        assert!(same_look(&press));
        assert_eq!(other.stamp().still(), Err(Stale::Input));
        // Its own delivery doesn't hold back the click that stands in for it.
        assert!(press.at((1.0, 1.0)).open_if(|| {
            let still = other.stamp().still();
            still.map_err(Unfit::Stale)
        }));
        drop(press);
        assert_eq!(other.stamp().still(), Ok(()));
    }

    /// `named`'s click as a run of its queued request makes it.
    fn queued_click(named: &ax::Named, display: &Forwarder, run: &RunStop, on: &Traffic) -> Gate {
        let forwarder = display.clone().for_run(Some(run));
        let epoch = forwarder.takeover_epoch();
        Gate::new(named.clone(), 90, "the click", forwarder, epoch, on.clone()).at((1.0, 1.0))
    }

    #[test]
    fn a_withdrawn_click_leaves_its_elements_view_as_it_was() {
        for admitted in [false, true] {
            let traffic = Traffic::default();
            let (_numbers, named) = ax::chat_field(&traffic);
            let display = Forwarder::for_display(90);
            let run = display.run_stop(Arc::default());
            let gate = queued_click(&named, &display, &run, &traffic);
            if admitted {
                assert!(same_look(&gate));
                assert_eq!(named.stamp().still(), Err(Stale::Input));
            }
            run.ended.store(true, Ordering::Release);
            assert!(!gate.open_if(|| unreachable!("a withdrawn click asks the app nothing")));
            let error = gate.check().unwrap_err();
            assert_eq!((error.code, error.sent), ("takeover", Some(false)));
            // Nothing went out, so the agent may still use what it read.
            assert_eq!(named.stamp().still(), Ok(()));
        }
    }

    #[test]
    fn a_click_a_takeover_cut_runs_again_only_on_a_view_read_after_it() {
        let traffic = Traffic::default();
        let (mut numbers, named) = ax::chat_field(&traffic);
        let display = Forwarder::for_display(91);
        // The user had the display between the claim and the click.
        let cut = display.run_stop(Arc::default());
        display.takeover(Takeover { on: true, epoch: 1 });
        numbers.sent(Sent::Navigate);
        display.takeover(Takeover {
            on: false,
            epoch: 2,
        });
        let gate = queued_click(&named, &display, &cut, &traffic);
        assert!(!same_look(&gate));
        assert_eq!(gate.check().unwrap_err().code, "takeover");
        // A call that comes now may run the request, on the element it was
        // asked with.
        let next = display.run_stop(Arc::default());
        let gate = queued_click(&named, &display, &next, &traffic);
        assert!(!same_look(&gate));
        let error = gate.check().unwrap_err();
        assert_eq!((error.code, error.sent), ("stale_element", Some(false)));
    }

    fn titled(title: &str) -> ax::Belongs {
        let ax::Belongs::Here(live) = ax::chat_field_here() else {
            unreachable!()
        };
        ax::Belongs::Here(crate::numbers::Live {
            title: Some(title.into()),
            ..live
        })
    }

    /// The app confirmed the edit, and says `found` right after.
    fn wrote(gate: &Gate, found: &ax::Belongs) {
        *gate.edited.lock() = Some(gate.named.edited_in(found));
    }

    #[test]
    fn an_edit_is_confirmed_only_under_the_title_it_left() {
        let (_numbers, gate) = gate(88, "set_value");
        assert!(gate.still_edits_in(titled("Alice")));
        assert!(!gate.still_edits_in(titled("Bob")));
        // The write set the title itself; a chat picked while its value
        // settled sets another.
        wrote(&gate, &titled("Alice (draft)"));
        assert!(gate.still_edits_in(titled("Alice (draft)")));
        assert!(!gate.still_edits_in(titled("Bob")));
        assert!(!gate.still_edits_in(ax::Belongs::Unanswered));
        wrote(&gate, &ax::Belongs::Unanswered);
        assert!(!gate.still_edits_in(titled("Bob")));
    }

    #[test]
    fn a_chat_shown_while_an_edit_settles_gets_none_of_its_numbers() {
        // What the app said right after the write, unless it didn't confirm
        // the write at all, and the title the numbers then hold for.
        for (n, (after, title)) in [
            (Some(titled("Alice")), "Alice"),
            (Some(titled("Alice (draft)")), "Alice (draft)"),
            (Some(ax::Belongs::Unanswered), "Alice"),
            (Some(ax::Belongs::Gone), "Alice"),
            (None, "Alice"),
        ]
        .into_iter()
        .enumerate()
        {
            for (live, still) in [(title, Ok(())), ("Bob", Err(Stale::View))] {
                let (mut numbers, gate) = gate(89, "set_value");
                assert!(same_look(&gate));
                if let Some(after) = &after {
                    wrote(&gate, after);
                }
                // The window shows `live` from here on.
                gate.settled(&mut numbers);
                let (number, face) = (gate.named.number(), gate.named.stamp().face().clone());
                assert_eq!(
                    numbers.check(number, &face, Some(live)),
                    still,
                    "{n} {live}"
                );
            }
        }
    }

    #[test]
    fn a_click_that_waited_needs_its_element_at_the_point() {
        let (_numbers, gate) = gate(86, "set_value");
        assert!(!gate.open_if(|| Err(Unfit::Moved)));
        assert_eq!(gate.check().unwrap_err().code, "stale_element");
        assert!(gate.open_if(|| Ok(())));
        assert!(gate.check().is_ok());
    }
}
