//! Random clicks, drags and moves with late, early and queued packets. The
//! simulated hardware knows where each packet really started, so every step's
//! travel is known.

use super::*;
use proptest::prelude::*;

const BUTTON: u8 = 1;

#[derive(Clone, Copy, Debug)]
enum Base {
    /// The last location the system reported.
    Last,
    /// Where this packet really started.
    Physical,
    /// Where the pointer was before the first correction since the last move.
    Uncorrected,
}

#[derive(Clone, Copy, Debug)]
struct Act {
    /// Press or release first, when set.
    click: bool,
    travel: i32,
    /// Corrections already landed under this packet, counted from the newest.
    queued: usize,
    early: bool,
    device: bool,
    base: Base,
}

fn acts() -> impl Strategy<Value = Vec<Act>> {
    let act = (
        prop::bool::weighted(0.4),
        prop_oneof![3 => -6..=6_i32, 1 => -40..=40_i32],
        prop_oneof![3 => Just(0_usize), 1 => 1..3_usize],
        any::<bool>(),
        prop::bool::weighted(0.4),
        prop_oneof![
            2 => Just(Base::Last),
            1 => Just(Base::Physical),
            1 => Just(Base::Uncorrected)
        ],
    )
        .prop_map(|(click, travel, queued, early, device, base)| Act {
            click,
            travel,
            queued,
            early,
            device,
            base,
        });
    prop::collection::vec(act, 1..24)
}

/// Every simulated coordinate is a whole point.
fn same(a: f64, b: f64) -> bool {
    (a - b).abs() < 0.5
}

struct Hardware {
    /// The pointer's location, then each correction no packet has shown yet.
    places: Vec<(f64, u64)>,
    last: f64,
    uncorrected: Option<f64>,
    /// Places an aligned click left behind, and when each correction away from them ended.
    unsure: Vec<(f64, u64)>,
    clock: u64,
    held: bool,
}

impl Hardware {
    fn left_behind(&self, landed: usize) -> Vec<(f64, u64)> {
        let ends = self.places.iter().skip(1).map(|place| place.1);
        let places = self.places.iter().map(|place| place.0);
        places.zip(ends).take(landed).collect()
    }

    fn press_or_release(&mut self, p: &mut ViewerPortal, at: impl Fn(f64) -> Point) {
        self.clock += 1;
        // Packets arrive in order: none after this one can start further back.
        // An aligned click corrects nothing, so it can't tell that they landed.
        let landed = self.places.len() - 1;
        let left = self.left_behind(landed);
        self.places.drain(..landed);
        let raw = self.places.last().unwrap().0;
        let input = if self.held {
            up(BUTTON, at(raw), self.clock)
        } else {
            down(BUTTON, at(raw), self.clock)
        };
        self.held = !self.held;
        let done = self.places.last().unwrap().1.max(self.clock) + 5;
        let mut moved = None;
        p.prepare(input, USERS).deliver(
            || None,
            |to| {
                moved = Some(to.0 - at(0.).0);
                Some(t(done))
            },
        );
        if moved.is_some() {
            self.unsure.clear();
        } else {
            self.unsure.extend(left);
        }
        if let Some(to) = moved {
            self.uncorrected.get_or_insert(raw);
            self.last = raw;
            self.places.push((to, done));
        }
    }
}

/// `Ok(false)` when the packets themselves leave two origins possible.
fn replay(acts: &[Act]) -> Result<bool, TestCaseError> {
    let (mut p, from) = visit(geom(), CENTER, 0);
    let at = |x: f64| (from.0 + x, from.1);
    p.send(device(Move, at(6.), (6., 0.), 10));
    let mut hw = Hardware {
        places: vec![(6., 0)],
        last: 6.,
        uncorrected: None,
        unsure: vec![],
        clock: 10,
        held: false,
    };
    let mut expected = 6.;
    for (step, act) in acts.iter().enumerate() {
        if act.click {
            hw.press_or_release(&mut p, at);
        }
        let landed = hw.places.len() - 1 - act.queued.min(hw.places.len() - 1);
        let next = hw.places.get(landed + 1).map(|place| place.1);
        let stamp = if act.early || next.is_some() {
            hw.clock + 1
        } else {
            hw.clock.max(hw.places[landed].1) + 1
        };
        if next.is_some_and(|done| done <= stamp) {
            continue;
        }
        hw.clock = stamp;
        let origin = hw.places[landed].0;
        let travel = f64::from(act.travel);
        let raw = origin + travel;
        if raw.abs() > 500. || (expected + travel).abs() > 240. {
            return Ok(true);
        }
        // Two corrections to one point look the same until the second lands.
        let places = hw.places.iter().chain(&hw.unsure);
        if places.filter(|place| same(place.0, origin)).count() > 1 {
            return Ok(false);
        }
        let kind = if hw.held { Drag(BUTTON) } else { Move };
        let base = match act.base {
            Base::Last => hw.last,
            Base::Physical => origin,
            Base::Uncorrected => hw.uncorrected.unwrap_or(hw.last),
        };
        let input = if act.device {
            device(kind, at(raw), (travel, 0.), stamp)
        } else {
            let ends = hw.places.iter().skip(1).map(|place| place.1);
            let places = hw.places.iter().map(|place| place.0);
            let possible = places.zip(ends.chain([u64::MAX])).chain(hw.unsure.clone());
            let possible = possible.filter(|&(place, end)| {
                let d = raw - place;
                end > stamp && (d == 0. || d * travel > 0.)
            });
            if possible.count() > 1 {
                return Ok(false);
            }
            PortalInput {
                motion: PortalMotion::quartz(
                    (raw - base, 0.),
                    (travel.signum() * travel.abs().min(1.), 0.),
                ),
                ..ev(kind, at(raw), STILL, stamp)
            }
        };
        let mut moved = None;
        let done = hw.places.last().unwrap().1.max(stamp) + 5;
        p.prepare(input, USERS).deliver(
            || None,
            |to| {
                moved = Some(to.0 - at(0.).0);
                Some(t(done))
            },
        );
        expected += travel;
        let got = p.surrogate().unwrap().0 - CENTER.0;
        prop_assert!(
            (got - expected).abs() < 1e-6,
            "step {step} {act:?}: travelled {} instead of {travel}",
            got - expected + travel
        );
        if kind == Move && !act.device && travel == 0. && same(raw, base) {
            // A stationary report doesn't prove that a correction landed either.
            let left = hw.left_behind(landed);
            hw.unsure.extend(left);
        } else {
            hw.unsure.clear();
        }
        hw.places.drain(..landed);
        hw.places[0].0 = raw;
        hw.last = raw;
        if kind == Move && (act.device || travel != 0. || !same(raw, base)) {
            hw.uncorrected = None;
        }
        if let Some(to) = moved {
            hw.uncorrected.get_or_insert(raw);
            hw.places.push((to, done));
        }
    }
    Ok(true)
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 4000, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn every_packet_moves_the_pointer_by_its_own_travel(acts in acts()) {
        replay(&acts)?;
    }
}

#[test]
fn a_stationary_report_queued_behind_a_correction_is_no_repost() {
    let act = |click, travel, queued, early, base| Act {
        click,
        travel,
        queued,
        early,
        device: false,
        base,
    };
    let acts = [
        act(true, 1, 2, true, Base::Uncorrected),
        act(true, 0, 1, false, Base::Last),
        act(false, 11, 0, false, Base::Last),
    ];
    assert!(replay(&acts).unwrap());
}
