//! Drags that another app posts. Each event starts at the last delivered
//! location and carries no device counts, and Quartz rounds its delta.

use super::*;
use proptest::prelude::*;

#[derive(Clone, Copy, Debug)]
enum Press {
    /// No device has moved the pointer yet, so none has shown its counts.
    OnEntry,
    /// Where the hardware is, after a move without counts.
    Uncounted,
    /// On the delivered location, after a counted move.
    Delivered,
    /// Where the hardware is, so Agent Screen corrects it.
    Corrected,
    /// On a title bar, whose first counted drag Agent Screen corrects.
    Title,
}

#[derive(Clone, Debug)]
struct Sweep {
    scale: f64,
    press: Press,
    /// Each step, and whether the button is released and pressed before it.
    steps: Vec<(Point, bool)>,
}

fn sweeps() -> impl Strategy<Value = Sweep> {
    let sixteenths = |n: i32| f64::from(n) / 16.;
    let axis = move || prop_oneof![-16..=16_i32, -160..=160_i32].prop_map(sixteenths);
    let press = prop_oneof![
        Just(Press::OnEntry),
        Just(Press::Uncounted),
        Just(Press::Delivered),
        Just(Press::Corrected),
        Just(Press::Title)
    ];
    let scale = prop::sample::select(vec![0.8, 1., 1.2167, 1.5, 2., 3.]);
    let step = ((axis(), axis()), prop::bool::weighted(0.15));
    (scale, press, prop::collection::vec(step, 1..12)).prop_map(|(scale, press, steps)| Sweep {
        scale,
        press,
        steps,
    })
}

/// A drag whose hardware side the test keeps, to know which places a delta fits.
struct Hand {
    portal: ViewerPortal,
    /// Where the Viewer should draw the pointer.
    point: Point,
    pressed: Point,
    dragging: bool,
    /// Where the last event that tells it was.
    last: Point,
    /// Where Agent Screen moved the pointer since the last move.
    corrected: Vec<Point>,
    /// Where the pointer was before the first correction.
    uncorrected: Option<Point>,
    /// An event since the last drawn one fits several places, so its travel is
    /// open.
    ambiguous: bool,
    counted: bool,
    ms: u64,
}

impl Hand {
    fn new(scale: f64, press: Press) -> Self {
        let (width, height) = (AGENT_BOUNDS.width / scale, AGENT_BOUNDS.height / scale);
        let picture = Rect::new(0., 0., width, height);
        let geometry = PortalGeometry::new(7, 42, picture, AGENT_BOUNDS, 24., true);
        let (portal, from) = visit(geometry, picture.mid(), 0);
        let mut hand = Self {
            portal,
            point: picture.mid(),
            pressed: picture.mid(),
            dragging: false,
            last: from,
            corrected: Vec::new(),
            uncorrected: None,
            ambiguous: false,
            counted: !matches!(press, Press::OnEntry | Press::Uncounted),
            ms: 10,
        };
        let moved = (from.0 + 10., from.1);
        if !matches!(press, Press::OnEntry) {
            let mut input = device(Move, moved, (10., 0.), 10);
            if matches!(press, Press::Uncounted) {
                input.motion = PortalMotion::quartz((10., 0.), STILL);
            }
            hand.send(input);
        }
        let delivered = hand.portal.target().unwrap();
        let at = if matches!(press, Press::Corrected | Press::Uncounted) {
            moved
        } else {
            delivered
        };
        hand.press(at);
        if matches!(press, Press::Title) {
            hand.portal.title(title_frame(at));
            hand.send(device(Drag(0), (at.0 + 5., at.1), (5., 0.), hand.ms));
            hand.point.0 += 5.;
            hand.dragging = true;
        }
        hand
    }

    fn send(&mut self, input: PortalInput) -> PortalStep {
        self.ms += 16;
        let mut corrected = None;
        let step = self.portal.prepare(input, USERS).deliver(
            || None,
            |at| {
                corrected = Some(at);
                Some(input.timestamp)
            },
        );
        // An aligned click corrects nothing, so it can't tell where it was.
        if input.kind.moves_pointer() || corrected.is_some() {
            self.last = input.raw;
        }
        if input.kind.moves_pointer() {
            self.corrected.clear();
        }
        self.corrected.extend(corrected);
        self.uncorrected = self.uncorrected.or_else(|| corrected.map(|_| input.raw));
        step
    }

    fn press(&mut self, at: Point) {
        self.send(down(0, at, self.ms));
        self.point = self.portal.surrogate().unwrap();
        self.pressed = self.point;
        self.dragging = false;
        self.ambiguous = false;
    }

    fn step(&mut self, step: Point) -> Result<(), TestCaseError> {
        let at = self.portal.target().unwrap();
        let raw = (at.0 + step.0, at.1 + step.1);
        let delta = (step.0.round(), step.1.round());
        let fits = |p: Point| ((raw.0 - p.0).round(), (raw.1 - p.1).round()) == delta;
        let earlier = [self.last].into_iter().chain(self.uncorrected);
        let places = earlier.clone().chain(self.corrected.iter().copied());
        let at_rest = places.clone().any(|p| p == raw) && earlier.chain([raw]).any(fits);
        // Without counts the device could have made the same move.
        let moved = !self.counted && places.into_iter().any(|p| p != at && fits(p));
        self.ambiguous |= at_rest || moved;
        let routed = self.send(PortalInput {
            motion: PortalMotion::quartz(delta, STILL),
            ..ev(Drag(0), raw, STILL, self.ms)
        });
        self.point = (self.point.0 + step.0, self.point.1 + step.1);
        let reach = (self.point.0 - self.pressed.0).hypot(self.point.1 - self.pressed.1);
        let held = matches!(routed, Hold { .. });
        if !self.ambiguous {
            prop_assert_eq!(held, !self.dragging && reach < 3.);
        }
        self.dragging = !held;
        if held {
            return Ok(());
        }
        let got = self.portal.surrogate().unwrap();
        let off = (got.0 - self.point.0).hypot(got.1 - self.point.1);
        let point = self.point;
        prop_assert!(
            self.ambiguous || off < 0.01,
            "{step:?} drew {got:?}, not {point:?}"
        );
        self.point = got;
        self.ambiguous = false;
        Ok(())
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 4000, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn a_posted_drag_keeps_its_travel(sweep in sweeps()) {
        let mut hand = Hand::new(sweep.scale, sweep.press);
        let start = hand.point;
        for (step, again) in sweep.steps {
            // Further out, the display's edge stops the window.
            if (hand.point.0 - start.0).hypot(hand.point.1 - start.1) > 30. {
                break;
            }
            if again {
                let at = hand.portal.target().unwrap();
                hand.send(up(0, at, hand.ms));
                hand.press(at);
            }
            hand.step(step)?;
        }
    }
}

#[test]
fn a_posted_drag_back_to_where_the_press_was_is_no_rest() {
    let mut hand = Hand::new(2., Press::Corrected);
    hand.step((-10., 0.)).unwrap();
    assert!(hand.dragging && !hand.ambiguous);
}

#[test]
fn half_a_point_only_fits_the_place_that_rounds_to_the_delta() {
    let mut hand = Hand::new(2., Press::OnEntry);
    hand.step((-1., 0.)).unwrap();
    hand.step((2.5, 2.)).unwrap();
    assert!(!hand.dragging && !hand.ambiguous);
}

#[test]
fn half_steps_in_a_window_drag_add_up() {
    let mut hand = Hand::new(3., Press::Title);
    let start = hand.point;
    for _ in 0..2 {
        hand.step((0.5, 0.)).unwrap();
        assert!(!hand.ambiguous);
    }
    assert_close(
        hand.portal.surrogate().unwrap(),
        (start.0 + 1., start.1),
        1e-6,
    );
}

#[test]
fn a_posted_drag_can_leave_the_place_the_press_was() {
    let mut hand = Hand::new(2., Press::Uncounted);
    hand.step((-5., 0.)).unwrap();
    hand.step((0.75, 0.)).unwrap();
    assert!(!hand.ambiguous);
}
