use crate::arrangement::{display_holding, effective_agent_display};
use crate::model::Rect;

const MAIN: Rect = Rect::new(0., 0., 1728., 1117.);
const REVIEW: Rect = Rect::new(-1440., -900., 1440., 900.);

#[test]
fn the_display_with_the_center_holds_the_window() {
    let displays = [(1, MAIN), (2309, REVIEW)];
    let on_review = Rect::new(-1440., -868., 1440., 865.);
    assert_eq!(display_holding(&on_review, &displays), Some(2309));
    let on_main = Rect::new(100., 60., 1440., 865.);
    assert_eq!(display_holding(&on_main, &displays), Some(1));
}

#[test]
fn a_window_with_its_center_off_every_display_belongs_to_the_one_it_overlaps() {
    let displays = [(1, MAIN), (2309, REVIEW)];
    // Center at (-1500, -500): left of the review display, on no display.
    let straddling = Rect::new(-2300., -700., 1600., 400.);
    assert_eq!(display_holding(&straddling, &displays), Some(2309));
    let effective =
        effective_agent_display(&straddling, &[(1, MAIN, false), (2309, REVIEW, true)], None)
            .map(|(id, _)| id);
    assert_eq!(effective, Some(2309), "the same display as the owner rule");
}

#[test]
fn a_window_on_no_display_belongs_to_none() {
    let displays = [(1, MAIN), (2309, REVIEW)];
    let lost = Rect::new(-5000., -5000., 400., 300.);
    assert_eq!(display_holding(&lost, &displays), None);
}
