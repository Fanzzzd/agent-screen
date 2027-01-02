use super::*;
use crate::real_click::{Button, Click as Press, element_operation, operation};
use serde_json::json;

const RIGHT: Press = Press {
    button: Button::Right,
    count: 1,
};

fn element_click(element: u64) -> Plan {
    let Plan::Click(click) = click_plan(1, None, 1, "left_click", "Notes") else {
        unreachable!("a click plan")
    };
    Plan::Click(Click {
        named: Some(HeldElement::new(element)),
        ..click
    })
}

fn named(input: &InputQueue, id: RequestId) -> Option<u64> {
    match input.plan(id) {
        Some(Plan::Click(click)) => click.named.as_ref()?.get().copied(),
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
    // A second submission that raced the first leaves it the element.
    let again = submit(&mut input, &a, &op, "Right-click", Some(element_click(6)));
    assert_eq!(again, id);
    assert_eq!(named(&input, id), Some(5));
}

#[test]
fn a_front_click_keeps_its_element_until_its_last_run_is_over() {
    let (mut input, a) = queued();
    let click = Front {
        element: Some(HeldElement::new(5_u64)),
        ..front(FrontMethod::Click, json!({}), 42, "Notes")
    };
    let id = input
        .submit_front(a.clone(), "elementAction 3".into(), "Click".into(), click)
        .unwrap();
    let keeps = |input: &mut InputQueue| {
        let element = input.front(id).and_then(|f| f.element.as_ref());
        assert_eq!(element.unwrap().get(), Some(&5_u64));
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
}

#[test]
fn an_element_goes_as_soon_as_its_request_ends() {
    let (mut input, a) = queued();
    let id = submit(&mut input, &a, "click 3", "Click", Some(element_click(5)));
    assert_eq!(named(&input, id), Some(5));
    input.withdraw(&a, id).unwrap();
    // How it ended can still be read.
    assert!(input.plan(id).is_some_and(Plan::on_element));
    assert_eq!(named(&input, id), None);
}

#[test]
fn a_loan_that_ran_is_recorded_without_its_element() {
    let (mut input, a) = queued();
    let id = submit(&mut input, &a, "click 3", "Click", Some(element_click(5)));
    approve(&mut input);
    run_loan(&mut input, id);
    let [(_, _, Plan::Click(click))] = input.ran() else {
        panic!("one click ran")
    };
    assert_eq!(
        click.named.as_ref().map(HeldElement::get::<u64>),
        Some(None)
    );
}
