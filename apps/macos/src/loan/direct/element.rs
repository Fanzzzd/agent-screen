use super::{direct_containment_ok, lift, observe_direct, pointer_step_ok};
use crate::mac::real_input::{self, Outcome};
use crate::mac::{ax, cg};
use crate::model::{DisplayId, Rect, WindowTarget};
use agent_screen_model::direct_input::{EndpointPids, TargetExpectation, verify_execution};
use agent_screen_model::real_click;
use std::sync::atomic::{AtomicBool, Ordering};

#[expect(
    clippy::too_many_arguments,
    reason = "direct element execution threads display, target, token, action, and cancellation hooks"
)]
pub(super) fn execute_direct_element(
    display: DisplayId,
    area: Rect,
    expected_area: Rect,
    window: WindowTarget,
    element: &ax::Element,
    action: &str,
    value: Option<&str>,
    secure_field: bool,
    user_allowed: bool,
    ok: &AtomicBool,
) -> Outcome {
    let reverify_ax = || {
        !real_input::touched()
            && direct_containment_ok(display, area, user_allowed, ok, || {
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
            && ok.load(Ordering::SeqCst)
            && crate::autonomy::user_displays()
    };
    match action {
        "scroll_into_view" => settled(
            ax::try_action_if(element, "AXScrollToVisible", reverify_ax),
            aborted,
            "the element cannot scroll into view",
        ),
        "focus" => settled(
            ax::set_attribute_if(
                element,
                "AXFocused",
                objc2_core_foundation::CFBoolean::new(true),
                reverify_ax,
            ),
            aborted,
            "the element cannot take focus",
        ),
        "increment" | "decrement" => {
            let ax_name = if action == "increment" {
                "AXIncrement"
            } else {
                "AXDecrement"
            };
            settled(
                ax::perform_if(element, ax_name, reverify_ax),
                aborted,
                "Accessibility did not confirm the element action",
            )
        }
        "insert_text" => {
            const REFUSED: &str =
                "the element takes no inserted text; click it and use computer type instead";
            let Some(text) = value else {
                return Outcome::Refused("value is required for insert_text");
            };
            if !ax::settable(element, "AXSelectedText") {
                return Outcome::Refused(REFUSED);
            }
            settled(
                ax::set_attribute_if(
                    element,
                    "AXSelectedText",
                    &objc2_core_foundation::CFString::from_str(text),
                    reverify_ax,
                ),
                aborted,
                REFUSED,
            )
        }
        "set_value" => {
            const REFUSED: &str =
                "the element rejected set_value; click it and use computer type instead";
            let Some(text) = value else {
                return Outcome::Refused("value is required for set_value");
            };
            if !ax::settable(element, "AXValue") {
                return Outcome::Refused(REFUSED);
            }
            settled(
                ax::set_attribute_if(
                    element,
                    "AXValue",
                    &objc2_core_foundation::CFString::from_str(text),
                    reverify_ax,
                ),
                aborted,
                REFUSED,
            )
        }
        "press" | "show_menu" => {
            let ax_name = if action == "press" {
                "AXPress"
            } else {
                "AXShowMenu"
            };
            match ax::try_action_if(element, ax_name, reverify_ax) {
                None => return aborted(),
                Some(true) => return Outcome::Done,
                Some(false) => {}
            }
            let button = if action == "show_menu" {
                real_click::Button::Right
            } else {
                real_click::Button::Left
            };
            let guard = Guard {
                display,
                area,
                expected_area,
                window,
                user_allowed,
                ok,
            };
            guard.click_element(element, button)
        }
        _ => Outcome::Refused("unsupported element action"),
    }
}

/// Why an element action was called off by a guard.
fn aborted() -> Outcome {
    if real_input::touched() {
        Outcome::Stopped("the user took the mouse or keyboard back")
    } else {
        Outcome::Stopped("the approval ended or target changed before the element action")
    }
}

/// The outcome of an Accessibility action that may have been called off:
/// `None` when a guard stopped it, else whether the element took it.
fn settled(
    result: Option<bool>,
    aborted: impl FnOnce() -> Outcome,
    refused: &'static str,
) -> Outcome {
    match result {
        None => aborted(),
        Some(true) => Outcome::Done,
        Some(false) => Outcome::Refused(refused),
    }
}

/// What a click on an element must still match: its window, on its display.
struct Guard<'a> {
    display: DisplayId,
    area: Rect,
    expected_area: Rect,
    window: WindowTarget,
    user_allowed: bool,
    ok: &'a AtomicBool,
}

impl Guard<'_> {
    /// Click the element where it is now, for an element that didn't take
    /// the Accessibility action.
    fn click_element(&self, element: &ax::Element, button: real_click::Button) -> Outcome {
        let Self {
            display,
            area,
            expected_area,
            window,
            user_allowed,
            ok,
        } = *self;
        // Recompute the element's live frame at execution time rather than
        // clicking a stale enqueue-time coordinate, and verify the exact
        // target window is topmost under the point both now and right
        // before pressing.
        let Some(at) = ax::frame(element)
            .map(|f| f.mid())
            .filter(|p| area.contains(*p))
        else {
            return Outcome::Refused(
                "Accessibility did not handle the action and the element has no clickable frame on this screen",
            );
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
        let click = real_click::Click::new(button, 1).expect("a single click is always valid");
        real_input::direct_click(at, click, objc2_core_graphics::CGEventFlags(0), || {
            pointer_step_ok(
                display,
                area,
                expected_area,
                at,
                Some(EndpointPids::host_only(window.pid)),
                Some(window.window_id),
                user_allowed,
                ok,
            )
        })
    }
}
