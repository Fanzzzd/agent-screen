use super::*;
use crate::real_click::{Button, Click as Press, element_operation, operation};
use serde_json::json;

const RIGHT: Press = Press {
    button: Button::Right,
    count: 1,
};

fn element_click(token: u64) -> Plan {
    let Plan::Click(click) = click_plan(1, None, 1, "left_click", "Notes") else {
        unreachable!("a click plan")
    };
    Plan::Click(Click {
        named: Some(token),
        ..click
    })
}

fn named(input: &InputQueue, id: RequestId) -> Option<u64> {
    match input.plan(id) {
        Some(Plan::Click(click)) => click.named,
        _ => None,
    }
}

fn queued() -> (InputQueue, Owner) {
    let mut input = queue();
    input.register(10, &owner(1));
    let a = input.owner(10, 1).unwrap();
    (input, a)
}

#[test]
fn a_click_at_the_elements_center_is_another_request_than_its_own_click() {
    let (mut input, a) = queued();
    let by_point = operation(7, (300.0, 250.0), RIGHT, 0);
    let by_element = element_operation(10, 7, 3, RIGHT);
    let point = submit(
        &mut input,
        &a,
        &by_point,
        "Right-click",
        Some(click_plan(1, None, 1, "left_click", "Notes")),
    );
    assert_eq!(input.join(&a, &by_element), None);
    assert_eq!(input.join(&a, &by_point), Some(point));
    // Nor does another element, another window or another display join.
    let element = submit(
        &mut input,
        &a,
        &by_element,
        "Right-click",
        Some(element_click(5)),
    );
    assert_ne!(element, point);
    for other in [
        element_operation(10, 7, 4, RIGHT),
        element_operation(10, 8, 3, RIGHT),
        element_operation(11, 7, 3, RIGHT),
        by_point,
    ] {
        assert_eq!(input.join(&a, &other), None, "{other}");
    }
    assert_eq!(input.join(&a, &by_element), Some(element));
}

#[test]
fn a_joined_click_keeps_the_element_it_was_asked_with() {
    let (mut input, a) = queued();
    let op = element_operation(10, 7, 3, RIGHT);
    let id = submit(&mut input, &a, &op, "Right-click", Some(element_click(5)));
    let waiters = |input: &InputQueue| input.queue.request(id).unwrap().waiters.count();
    let before = waiters(&input);
    assert_eq!(input.join(&a, &op), Some(id));
    assert_eq!(waiters(&input), before + 1);
    assert_eq!(named(&input, id), Some(5));
    // A second submission that raced the first gives its own element back.
    let again = submit(&mut input, &a, &op, "Right-click", Some(element_click(6)));
    assert_eq!(again, id);
    assert_eq!(named(&input, id), Some(5));
    assert_eq!(input.drain_retired_element_tokens(), [6]);

    input.decline(input.queue.approval());
    assert_eq!(input.drain_retired_element_tokens(), [5]);
    assert_eq!(named(&input, id), None);
}

#[test]
fn a_front_click_releases_its_element_once_it_is_over() {
    let (mut input, a) = queued();
    let waiting = |element| Front {
        element: Some(element),
        ..front(FrontMethod::Click, json!({}), 42, "Notes")
    };
    let ask = |input: &mut InputQueue, op: &str, element| {
        input
            .submit_front(a.clone(), op.into(), "Click".into(), waiting(element))
            .unwrap()
    };
    let id = ask(&mut input, "elementAction 3", 5);
    assert_eq!(ask(&mut input, "elementAction 3", 6), id);
    assert_eq!(input.drain_retired_element_tokens(), [6]);
    assert_eq!(input.front(id).and_then(|f| f.element), Some(5));
    // A newer action replaces it.
    ask(&mut input, "elementAction 4", 7);
    assert_eq!(input.drain_retired_element_tokens(), [5]);
    input.end_display(10);
    assert_eq!(input.drain_retired_element_tokens(), [7]);
}

#[test]
fn a_front_click_keeps_its_element_until_its_last_run_is_over() {
    let (mut input, a) = queued();
    let click = Front {
        element: Some(5),
        ..front(FrontMethod::Click, json!({}), 42, "Notes")
    };
    let id = input
        .submit_front(a.clone(), "elementAction 3".into(), "Click".into(), click)
        .unwrap();
    let keeps = |input: &mut InputQueue| {
        assert_eq!(input.front(id).and_then(|f| f.element), Some(5));
        assert!(input.drain_retired_element_tokens().is_empty());
    };
    // A Takeover cuts the first run, and the request waits detached.
    let mut seat = input.submitter_seat(id);
    assert!(input.claim_front(id, false, &mut seat).is_some());
    input.takeover(10, true);
    input.takeover(10, false);
    keeps(&mut input);
    input.requeue_front(id);
    keeps(&mut input);
    // A new call runs it, and the agent withdraws it meanwhile.
    let mut seat = input.attach(id);
    assert!(input.claim_front(id, false, &mut seat).is_some());
    input.withdraw(&a, id).unwrap();
    keeps(&mut input);
    input.requeue_front(id);
    assert_eq!(input.drain_retired_element_tokens(), [5]);
}
