//! Random clicks, drags and moves with late, early and queued packets. The
//! simulated hardware knows where each packet really started, so every step's
//! travel is known.

use super::*;
use proptest::prelude::*;

const BUTTON: u8 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    Device,
    /// Quartz with the device's counts, which tell its direction.
    Counted,
    /// Quartz without counts.
    Uncounted,
}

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
    source: Source,
    base: Base,
}

fn acts() -> impl Strategy<Value = Vec<Act>> {
    let act = (
        prop::bool::weighted(0.4),
        prop_oneof![3 => -6..=6_i32, 1 => -40..=40_i32],
        prop_oneof![3 => Just(0_usize), 1 => 1..3_usize],
        any::<bool>(),
        prop_oneof![
            40 => Just(Source::Device),
            54 => Just(Source::Counted),
            6 => Just(Source::Uncounted)
        ],
        prop_oneof![
            2 => Just(Base::Last),
            1 => Just(Base::Physical),
            1 => Just(Base::Uncorrected)
        ],
    )
        .prop_map(|(click, travel, queued, early, source, base)| Act {
            click,
            travel,
            queued,
            early,
            source,
            base,
        });
    prop::collection::vec(act, 1..24)
}

/// Every simulated coordinate is a whole point.
fn same(a: f64, b: f64) -> bool {
    (a - b).abs() < 0.5
}

/// The hardware pointer, and what the packets so far leave open about it.
struct Hardware {
    /// Each place a packet can still leave, and when the correction to it ended.
    places: Vec<(f64, u64)>,
    /// The place the pointer is really at.
    at: usize,
    /// How many places after the first one packets really passed.
    passed: usize,
    /// How many places after the first one packets can have passed.
    passable: usize,
    last: f64,
    uncorrected: Option<f64>,
    clock: u64,
    held: bool,
}

impl Hardware {
    /// The places the pointer really has ahead, starting with its own.
    fn ahead(&self) -> Vec<usize> {
        let next = self.at.max(self.passed) + 1;
        [self.at]
            .into_iter()
            .chain(next..self.places.len())
            .collect()
    }

    fn end(&self, i: usize) -> u64 {
        let next = if i == 0 { self.passable + 1 } else { i + 1 };
        self.places.get(next).map_or(u64::MAX, |place| place.1)
    }

    fn correction_ends(&self) -> u64 {
        self.places.last().unwrap().1.max(self.clock) + 5
    }

    fn corrected(&mut self, raw: f64, to: Option<f64>, done: u64) {
        if let Some(to) = to {
            self.uncorrected.get_or_insert(raw);
            self.places.push((to, done));
        }
    }

    /// A packet left `real`, and nothing tells the places from `first` to `last` apart.
    fn left(&mut self, real: usize, (first, last): (usize, usize), raw: f64) {
        self.passed = if real == 0 { self.passed } else { real - first };
        self.passable = if first == 0 {
            self.passable.max(last)
        } else {
            last - first
        };
        self.places.drain(..first);
        self.places[0].0 = raw;
        self.at = 0;
        // A stamp after a correction ended proves that it landed.
        let ended = self.places.iter().skip(1);
        let landed = ended.take_while(|place| place.1 <= self.clock).count();
        self.places.drain(1..=landed);
        self.passed = self.passed.saturating_sub(landed);
        self.passable = self.passable.saturating_sub(landed);
    }

    fn press_or_release(&mut self, p: &mut ViewerPortal, at: impl Fn(f64) -> Point) {
        self.clock += 1;
        // Packets arrive in order: none after this one can start further back.
        self.at = *self.ahead().last().unwrap();
        let raw = self.places[self.at].0;
        let input = if self.held {
            up(BUTTON, at(raw), self.clock)
        } else {
            down(BUTTON, at(raw), self.clock)
        };
        self.held = !self.held;
        let done = self.correction_ends();
        // An aligned click corrects nothing, so it can't tell where it was.
        if let Some(to) = deliver(p, input, done) {
            self.left(self.at, (self.at, self.at), raw);
            self.last = raw;
            self.corrected(raw, Some(to - at(0.).0), done);
        }
    }
}

fn deliver(p: &mut ViewerPortal, input: PortalInput, done: u64) -> Option<f64> {
    let mut moved = None;
    p.prepare(input, USERS).deliver(
        || None,
        |to| {
            moved = Some(to.0);
            Some(t(done))
        },
    );
    moved
}

/// `Ok(false)` when some packet fits several places. Its travel is not checked,
/// but the packets after it are.
fn replay(acts: &[Act]) -> Result<bool, TestCaseError> {
    let (mut p, from) = visit(geom(), CENTER, 0);
    let at = |x: f64| (from.0 + x, from.1);
    p.send(device(Move, at(6.), (6., 0.), 10));
    let mut hw = Hardware {
        places: vec![(6., 0)],
        at: 0,
        passed: 0,
        passable: 0,
        last: 6.,
        uncorrected: None,
        clock: 10,
        held: false,
    };
    let mut expected = 6.;
    let mut clear = true;
    for (step, act) in acts.iter().enumerate() {
        if act.click {
            hw.press_or_release(&mut p, at);
        }
        let ahead = hw.ahead();
        let chosen = ahead.len() - 1 - act.queued.min(ahead.len() - 1);
        let real = ahead[chosen];
        let next = ahead.get(chosen + 1).map(|&i| hw.places[i].1);
        let stamp = if act.early || next.is_some() {
            hw.clock + 1
        } else {
            hw.clock.max(hw.places[real].1) + 1
        };
        if next.is_some_and(|done| done <= stamp) {
            continue;
        }
        hw.clock = stamp;
        let origin = hw.places[real].0;
        let travel = f64::from(act.travel);
        let raw = origin + travel;
        if raw.abs() > 500. || (expected + travel).abs() > 240. {
            return Ok(clear);
        }
        let kind = if hw.held { Drag(BUTTON) } else { Move };
        let base = match act.base {
            Base::Last => hw.last,
            Base::Physical => origin,
            Base::Uncorrected => hw.uncorrected.unwrap_or(hw.last),
        };
        // Without counts, a move that ends on a place or reports no delta is
        // the same packet as a report at rest. One that starts where the last
        // was delivered is posted by an app, see `posted`.
        let posted = (at(base).0 - p.target().unwrap().0).abs() <= 0.5;
        let resting = same(raw, base) || hw.places.iter().any(|place| same(raw, place.0));
        let source = match act.source {
            Source::Uncounted if resting || posted => Source::Counted,
            source => source,
        };
        let is_device = source == Source::Device;
        let input = if is_device {
            device(kind, at(raw), (travel, 0.), stamp)
        } else {
            let counts = if source == Source::Counted {
                (travel.signum() * travel.abs().min(1.), 0.)
            } else {
                STILL
            };
            PortalInput {
                motion: PortalMotion::quartz((raw - base, 0.), counts),
                ..ev(kind, at(raw), STILL, stamp)
            }
        };
        let fits = |&i: &usize| {
            let d = raw - hw.places[i].0;
            same(hw.places[i].0, origin)
                || source == Source::Uncounted
                || (!is_device && hw.end(i) > stamp && (d == 0. || d * travel > 0.))
        };
        let fitting: Vec<_> = (0..hw.places.len()).filter(fits).collect();
        let range = (fitting[0], fitting[fitting.len() - 1]);
        // It moves nothing, wherever it was.
        let report = kind == Move && !is_device && travel == 0. && same(raw, base);
        let done = hw.correction_ends();
        let moved = deliver(&mut p, input, done).map(|to| to - at(0.).0);
        let got = p.surrogate().unwrap().0 - CENTER.0;
        let unsure = !is_device && !report && range.0 != range.1;
        prop_assert!(
            unsure || (got - expected - travel).abs() < 1e-6,
            "step {step} {act:?}: travelled {} instead of {travel}",
            got - expected
        );
        clear &= !unsure;
        expected = got;
        hw.last = raw;
        if report {
            hw.at = real;
        } else {
            hw.left(real, range, raw);
            if kind == Move {
                hw.uncorrected = None;
            }
        }
        hw.corrected(raw, moved, done);
    }
    Ok(clear)
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 4000, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn every_packet_moves_the_pointer_by_its_own_travel(acts in acts()) {
        replay(&acts)?;
    }
}

fn quartz(click: bool, travel: i32, queued: usize, early: bool, base: Base) -> Act {
    Act {
        click,
        travel,
        queued,
        early,
        source: Source::Counted,
        base,
    }
}

#[test]
fn a_stationary_report_queued_behind_a_correction_is_no_repost() {
    let acts = [
        quartz(true, 1, 2, true, Base::Uncorrected),
        quartz(true, 0, 1, false, Base::Last),
        quartz(false, 11, 0, false, Base::Last),
    ];
    assert!(replay(&acts).unwrap());
}

#[test]
fn a_packet_that_fits_two_places_leaves_the_next_one_exact() {
    let acts = [
        quartz(true, 20, 1, true, Base::Last),
        quartz(false, 1, 0, false, Base::Last),
    ];
    assert!(!replay(&acts).unwrap());
}

#[test]
fn a_drag_without_counts_leaves_the_place_its_delta_names() {
    let (mut p, from) = visit(geom(), CENTER, 0);
    let at = |x: f64| (from.0 + x, from.1);
    let drag = |x, delta, counts, time| PortalInput {
        motion: PortalMotion::quartz((delta, 0.), (counts, 0.)),
        ..ev(Drag(BUTTON), at(x), STILL, time)
    };
    p.send(device(Move, at(6.), (6., 0.), 10));
    deliver(&mut p, down(BUTTON, at(6.), 11), 16);
    p.send(drag(26., 20., 1., 12));
    let before = p.surrogate().unwrap();
    p.send(drag(13., 1., 0., 17));
    assert_eq!(p.surrogate(), Some((before.0 + 1., before.1)));
}
