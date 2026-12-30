use super::super::{LoanAuth, Reporting, unfit};
use super::{Pressed, direct_containment_ok, lift, observe_direct, pointer_step_ok};
use crate::mac::real_input::{self, Outcome};
use crate::mac::{ax, cg};
use crate::model::{DisplayId, Rect, WindowTarget};
use agent_screen_model::direct_input::{
    ElementOpKind, EndpointPids, TargetExpectation, classify_element_action, verify_execution,
};
use agent_screen_model::real_click;
use std::cell::Cell;

const NO_FRAME: &str = "the element has no clickable frame on this screen";
const AX_NO_FRAME: &str =
    "Accessibility did not handle the action and the element has no clickable frame on this screen";

#[expect(
    clippy::too_many_arguments,
    reason = "direct element execution threads display, target, token, action, and cancellation hooks"
)]
pub(super) fn execute_direct_element(
    display: DisplayId,
    area: Rect,
    expected_area: Rect,
    window: WindowTarget,
    named: &ax::Named,
    action: &str,
    value: Option<&str>,
    secure_field: bool,
    user_allowed: bool,
    auth: LoanAuth<'_>,
    report: &Reporting,
) -> Outcome {
    let element = named.element();
    // The last look at the element, after the wait for its app's turn.
    let held_back = Cell::new(None);
    let still_seen = || {
        let looked = named.look(None).map_err(unfit);
        held_back.set(looked.as_ref().err().copied());
        looked.is_ok()
    };
    let unsent = || held_back.take().map_or_else(aborted, Outcome::Refused);
    let reverify_ax = || {
        still_seen()
            && !real_input::touched()
            && direct_containment_ok(display, area, user_allowed, auth, || {
                let live = observe_direct(display, area, None, None, Some(window), false);
                verify_execution(
                    expected_area,
                    TargetExpectation::Element {
                        expect_pid: window.pid,
                        secure_field,
                    },
                    &live,
                    lift(user_allowed),
                )
                .err()
            })
            && !real_input::touched()
            && auth.valid()
            && crate::autonomy::user_displays()
    };
    let guard = Guard {
        display,
        area,
        expected_area,
        window,
        user_allowed,
        auth,
        report,
    };
    if let Some(ElementOpKind::Click(click)) = classify_element_action(action) {
        return guard.click_element(named, click, NO_FRAME);
    }
    match action {
        "scroll_into_view" => match ax::try_action_if(element, "AXScrollToVisible", reverify_ax) {
            None => unsent(),
            Some(true) => Outcome::Done,
            Some(false) => Outcome::Refused("the element cannot scroll into view"),
        },
        "focus" => settled(
            ax::set_attribute_result_if(
                element,
                "AXFocused",
                objc2_core_foundation::CFBoolean::new(true),
                reverify_ax,
            ),
            "the element cannot take focus",
            unsent,
        ),
        "increment" | "decrement" => {
            let ax_name = if action == "increment" {
                "AXIncrement"
            } else {
                "AXDecrement"
            };
            settled(
                ax::action_result_if(element, ax_name, reverify_ax),
                "the element does not take the action",
                unsent,
            )
        }
        "insert_text" => {
            let refused =
                "the element takes no inserted text; click it and use computer type instead";
            let Some(text) = value else {
                return Outcome::Refused("value is required for insert_text");
            };
            write_text(
                element,
                "AXSelectedText",
                text,
                refused,
                reverify_ax,
                unsent,
            )
        }
        "set_value" => {
            let refused = "the element rejected set_value; click it and use computer type instead";
            let Some(text) = value else {
                return Outcome::Refused("value is required for set_value");
            };
            write_text(element, "AXValue", text, refused, reverify_ax, unsent)
        }
        "press" | "show_menu" => {
            let ax_name = if action == "press" {
                "AXPress"
            } else {
                "AXShowMenu"
            };
            match ax::try_action_if(element, ax_name, reverify_ax) {
                None => return unsent(),
                Some(true) => return Outcome::Done,
                Some(false) => {}
            }
            let button = if action == "show_menu" {
                real_click::Button::Right
            } else {
                real_click::Button::Left
            };
            guard.click_element(named, real_click::Click { button, count: 1 }, AX_NO_FRAME)
        }
        _ => Outcome::Refused("unsupported element action"),
    }
}

/// The loan stopped before the element action went out.
pub(super) fn aborted() -> Outcome {
    Outcome::Refused(if real_input::touched() {
        "the user took the mouse or keyboard back"
    } else {
        "the approval ended or target changed before the element action"
    })
}

fn write_text(
    element: &ax::Element,
    name: &str,
    text: &str,
    refused: &'static str,
    allowed: impl FnOnce() -> bool,
    unsent: impl FnOnce() -> Outcome,
) -> Outcome {
    if !ax::settable(element, name) {
        return Outcome::Refused(refused);
    }
    let text = objc2_core_foundation::CFString::from_str(text);
    let result = ax::set_attribute_result_if(element, name, &text, allowed);
    settled(result, refused, unsent)
}

fn settled(
    result: Option<ax::Action>,
    refused: &'static str,
    unsent: impl FnOnce() -> Outcome,
) -> Outcome {
    match result {
        None => unsent(),
        Some(ax::Action::Done) => Outcome::Done,
        Some(ax::Action::NotTaken) => Outcome::Refused(refused),
        Some(ax::Action::Unsure(_)) => {
            Outcome::Stopped("the app did not confirm the element action, so it may have run")
        }
    }
}

struct Guard<'a> {
    display: DisplayId,
    area: Rect,
    expected_area: Rect,
    window: WindowTarget,
    user_allowed: bool,
    auth: LoanAuth<'a>,
    report: &'a Reporting,
}

impl Guard<'_> {
    fn click_element(
        &self,
        named: &ax::Named,
        click: real_click::Click,
        no_frame: &'static str,
    ) -> Outcome {
        let Self {
            display,
            area,
            expected_area,
            window,
            user_allowed,
            auth,
            report,
        } = *self;
        // Recompute the element's live frame at execution time rather than
        // clicking a stale enqueue-time coordinate, and verify the exact
        // target window is topmost under the point both now and right
        // before pressing.
        let Some(at) = ax::frame(named.element())
            .map(|f| f.mid())
            .filter(|p| area.contains(*p))
        else {
            return Outcome::Refused(no_frame);
        };
        let Some(hit) = cg::user_display_hit_at(at) else {
            return Outcome::Refused("the target window is no longer under the element");
        };
        if hit.is_self_ui {
            return Outcome::Refused("cannot send direct input to Agent Screen's own window");
        }
        if !hit.owner_known
            || hit.target.window_id != window.window_id
            || hit.target.pid != window.pid
        {
            return Outcome::Refused("another window now covers the element");
        }
        let live = observe_direct(display, area, Some(at), None, None, false);
        if let Err(why) = verify_execution(
            expected_area,
            TargetExpectation::Pointer {
                point: at,
                expect_pids: Some(EndpointPids::host_only(window.pid)),
            },
            &live,
            lift(user_allowed),
        ) {
            return Outcome::Refused(why);
        }
        if let Err(why) = named.look(Some(at)) {
            return Outcome::Refused(unfit(why));
        }
        let pressed = Pressed {
            window: Some(window.window_id),
            pids: Some(EndpointPids::host_only(window.pid)),
            user_allowed,
        };
        real_input::direct_click(
            at,
            click,
            objc2_core_graphics::CGEventFlags(0),
            auth,
            || {
                pointer_step_ok(
                    display,
                    area,
                    expected_area,
                    at,
                    Some(EndpointPids::host_only(window.pid)),
                    Some(window.window_id),
                    user_allowed,
                    auth,
                )
            },
            || report.clicks(at, window.window_id),
            |held| pressed.release_point(held),
            || pressed.app(),
        )
    }
}

#[test]
fn an_element_action_counts_as_sent_only_once_the_app_got_it() {
    use objc2_application_services::AXError;
    let sent = |result| settled(result, "refused", aborted).receipt().1;
    assert!(!sent(None));
    assert!(!sent(Some(ax::Action::NotTaken)));
    assert!(sent(Some(ax::Action::Unsure(AXError::CannotComplete))));
    assert!(sent(Some(ax::Action::Done)));
}
