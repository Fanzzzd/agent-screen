use super::*;

/// This Mac's built-in display at its default 1728 × 1117 points, as
/// `NSScreen` reports its auxiliary areas: the left one ends at 771, the
/// right one starts at 956, with a 32 pt safe-area top.
const MACBOOK: Screen = Screen {
    width: 1728.0,
    height: 1117.0,
    scale: 2.0,
    bezel: Bezel::MACBOOK_PRO_16,
    notch: Some(Notch {
        left: 771.0,
        right: 956.0,
        depth: 32.0,
    }),
};

/// How far a corner reaches along its edges, in points.
fn reach_of(c: Corner, scale: f64) -> f64 {
    c.radius / scale * c.extent()
}

fn near(a: Point, b: Point) -> bool {
    (a.0 - b.0).abs() < 1e-6 && (a.1 - b.1).abs() < 1e-6
}

fn ends(o: &Outline) -> Vec<Point> {
    o.segments
        .iter()
        .map(|s| match *s {
            Segment::Line(p) | Segment::Curve(_, _, p) => p,
        })
        .collect()
}

/// Points along the outline, a few per curve.
fn walk(shape: &Outline) -> Vec<Point> {
    let mut at = shape.start;
    let mut out = vec![at];
    for seg in &shape.segments {
        match *seg {
            Segment::Line(end) => out.push(end),
            Segment::Curve(c1, c2, end) => {
                for i in 1..=16 {
                    let t = f64::from(i) / 16.0;
                    let rest = 1.0 - t;
                    let bezier = |q0: f64, q1: f64, q2: f64, q3: f64| {
                        rest * rest * rest * q0
                            + 3.0 * rest * rest * t * q1
                            + 3.0 * rest * t * t * q2
                            + t * t * t * q3
                    };
                    out.push((
                        bezier(at.0, c1.0, c2.0, end.0),
                        bezier(at.1, c1.1, c2.1, end.1),
                    ));
                }
            }
        }
        at = ends(&Outline {
            start: at,
            segments: vec![*seg],
        })[0];
    }
    out
}

#[test]
fn an_external_display_is_its_frame() {
    let o = outline(Screen {
        width: 2560.0,
        height: 1440.0,
        scale: 2.0,
        bezel: Bezel::SQUARE,
        notch: None,
    });
    assert_eq!(o.start, (0.0, 0.0));
    assert_eq!(
        o.segments,
        [(2560.0, 0.0), (2560.0, 1440.0), (0.0, 1440.0), (0.0, 0.0)].map(Segment::Line)
    );
}

#[test]
fn the_outline_closes_where_it_starts() {
    for screen in [
        MACBOOK,
        Screen {
            notch: None,
            ..MACBOOK
        },
    ] {
        let o = outline(screen);
        assert!(near(*ends(&o).last().unwrap(), o.start));
    }
}

#[test]
fn top_corners_are_rounded_and_bottom_corners_square() {
    let o = outline(Screen {
        notch: None,
        ..MACBOOK
    });
    let reach = reach_of(Bezel::MACBOOK_PRO_16.top, 2.0);
    let (w, h) = (MACBOOK.width, MACBOOK.height);
    assert!(near(o.start, (reach, 0.0)));
    let e = ends(&o);
    // Along the top to the top-right corner, its curve down onto the
    // right side, straight to the square bottom corners, and up the
    // left side into the top-left corner's curve.
    assert!(near(e[0], (w - reach, 0.0)));
    assert!(near(e[3], (w, reach)));
    assert!(near(e[4], (w, h)));
    assert!(near(e[5], (0.0, h)));
    assert!(near(e[6], (0.0, reach)));
    assert!(near(e[9], (reach, 0.0)));
    assert_eq!(e.len(), 10);
    assert!(matches!(o.segments[4], Segment::Line(_)));
    assert!(matches!(o.segments[5], Segment::Line(_)));
}

#[test]
fn a_top_corner_leaves_and_meets_its_edges_along_them() {
    // The top-right corner: three cubics that leave the top edge along
    // it, reach the side along it, and mirror about the corner's
    // diagonal.
    let o = outline(Screen {
        notch: None,
        ..MACBOOK
    });
    let w = MACBOOK.width;
    let mut at = ends(&o)[0];
    let mut cubics = Vec::new();
    for seg in &o.segments[1..4] {
        let Segment::Curve(c1, c2, end) = *seg else {
            panic!("{seg:?}")
        };
        cubics.push([at, c1, c2, end]);
        at = end;
    }
    assert!(cubics[0][1].1.abs() < 1e-9);
    assert!((cubics[2][2].0 - w).abs() < 1e-9);
    let flip = |q: Point| (w - q.1, w - q.0);
    let [start, c1, c2, end] = cubics[1];
    assert!(near(flip(start), end));
    assert!(near(flip(c1), c2));
    assert!(near(flip(cubics[0][0]), cubics[2][3]));
}

/// Each smoothing's cubics, from the start of the curve to its end.
fn corner_cubics(smoothing: f64) -> Vec<[Point; 4]> {
    let c = Corner::new(10.0, smoothing);
    let mut at = (c.extent() * 10.0, 0.0);
    c.cubics(10.0)
        .into_iter()
        .map(|[a, b, p]| {
            let cubic = [at, a, b, p];
            at = p;
            cubic
        })
        .collect()
}

#[test]
fn no_smoothing_is_a_circular_corner() {
    let cubics = corner_cubics(0.0);
    assert_eq!(cubics.len(), 1);
    let [s, a, b, p] = cubics[0];
    assert!(near(s, (10.0, 0.0)) && near(p, (0.0, 10.0)));
    // Its middle is on the circle about (10, 10), to the 0.03% one
    // cubic per quarter circle allows.
    let mid = (
        (s.0 + 3.0 * a.0 + 3.0 * b.0 + p.0) / 8.0,
        (s.1 + 3.0 * a.1 + 3.0 * b.1 + p.1) / 8.0,
    );
    assert!(((mid.0 - 10.0).hypot(mid.1 - 10.0) - 10.0).abs() < 1e-3);
}

#[test]
fn a_smoothed_corner_is_an_arc_eased_onto_both_edges() {
    for smoothing in [0.5, 0.6, 0.78, 0.92] {
        let cubics = corner_cubics(smoothing);
        assert_eq!(cubics.len(), 3);
        let reach = 10.0 * (1.0 + smoothing);
        assert!(near(cubics[0][0], (reach, 0.0)));
        assert!(near(cubics[2][3], (0.0, reach)));
        // The arc's ends are on the corner's circle.
        for q in [cubics[1][0], cubics[1][3]] {
            assert!(
                ((q.0 - 10.0).hypot(q.1 - 10.0) - 10.0).abs() < 1e-9,
                "{q:?}"
            );
        }
        // No kink where one cubic meets the next.
        for pair in cubics.windows(2) {
            let (into, out) = (pair[0], pair[1]);
            let d0 = (into[3].0 - into[2].0, into[3].1 - into[2].1);
            let d1 = (out[1].0 - out[0].0, out[1].1 - out[0].1);
            let cross = d0.0 * d1.1 - d0.1 * d1.0;
            assert!(cross.abs() < 1e-9 * d0.0.hypot(d0.1) * d1.0.hypot(d1.1));
            assert!(d0.0 * d1.0 + d0.1 * d1.1 > 0.0);
        }
    }
    // All smoothing: the two easing curves meet with no arc between.
    assert_eq!(corner_cubics(1.0).len(), 2);
}

#[test]
fn radii_scale_with_the_panel_not_the_backing_store() {
    // 1800 points on the 3456-pixel panel: 1.92 panel pixels a point.
    let o = outline(Screen {
        width: 1800.0,
        height: 1169.0,
        scale: 3456.0 / 1800.0,
        notch: None,
        ..MACBOOK
    });
    let reach = reach_of(Bezel::MACBOOK_PRO_16.top, 1.92);
    assert!(near(o.start, (reach, 0.0)));
}

#[test]
fn the_notch_is_traced_down_its_sides_and_along_its_bottom() {
    let n = Notch::from_areas(1728.0, 771.0, 956.0, 32.0);
    let o = outline(Screen {
        notch: Some(n),
        ..MACBOOK
    });
    let fillet = reach_of(Bezel::MACBOOK_PRO_16.notch_fillet, 2.0);
    let lower = reach_of(Bezel::MACBOOK_PRO_16.notch_corner, 2.0);
    let lines: Vec<(Point, Point)> = {
        let mut at = o.start;
        let mut v = Vec::new();
        for s in &o.segments {
            match *s {
                Segment::Line(p) => {
                    v.push((at, p));
                    at = p;
                }
                Segment::Curve(_, _, p) => at = p,
            }
        }
        v
    };
    let has = |a: Point, b: Point| lines.iter().any(|&(p, q)| near(p, a) && near(q, b));
    // The top edge runs to the fillet, which turns down the notch's
    // side; the side runs straight to the lower corner, the bottom
    // straight between the lower corners, and back up the other side.
    let top_reach = reach_of(Bezel::MACBOOK_PRO_16.top, 2.0);
    assert!(has((top_reach, 0.0), (n.left - fillet, 0.0)));
    assert!(has((n.left, fillet), (n.left, n.depth - lower)));
    assert!(has((n.left + lower, n.depth), (n.right - lower, n.depth)));
    assert!(has((n.right, n.depth - lower), (n.right, fillet)));
    assert!(has(
        (n.right + fillet, 0.0),
        (MACBOOK.width - top_reach, 0.0)
    ));
}

#[test]
fn a_notch_rounded_to_whole_points_is_centred() {
    // This Mac's areas, half a point left of the centre.
    let n = Notch::from_areas(1728.0, 771.0, 956.0, 32.0);
    assert_eq!((n.left, n.right, n.depth), (771.5, 956.5, 32.0));
    // Already centred, unchanged.
    let n = Notch::from_areas(1512.0, 663.0, 849.0, 32.0);
    assert_eq!((n.left, n.right), (663.0, 849.0));
    // Far off centre: as reported.
    let n = Notch::from_areas(1728.0, 700.0, 900.0, 32.0);
    assert_eq!((n.left, n.right), (700.0, 900.0));
}

fn outline_points(o: &Outline) -> Vec<Point> {
    core::iter::once(o.start)
        .chain(o.segments.iter().flat_map(|s| match *s {
            Segment::Line(p) => vec![p],
            Segment::Curve(a, b, p) => vec![a, b, p],
        }))
        .collect()
}

#[test]
fn the_outline_is_symmetric_about_the_centre() {
    let screen = Screen {
        notch: Some(Notch::from_areas(1728.0, 771.0, 956.0, 32.0)),
        ..MACBOOK
    };
    // Every defining point has its mirror image among them.
    let points = outline_points(&outline(screen));
    for &(x, y) in &points {
        let mirror = (screen.width - x, y);
        assert!(points.iter().any(|&q| near(q, mirror)), "{mirror:?}");
    }
}

#[test]
fn the_outline_stays_on_the_glass() {
    let n = Notch::from_areas(1728.0, 771.0, 956.0, 32.0);
    for screen in [
        MACBOOK,
        Screen {
            notch: Some(n),
            ..MACBOOK
        },
        Screen {
            bezel: Bezel::SQUARE,
            ..MACBOOK
        },
    ] {
        let o = outline(screen);
        for (x, y) in outline_points(&o).into_iter().chain(walk(&o)) {
            assert!((-1e-9..=screen.width + 1e-9).contains(&x), "{x}");
            assert!((-1e-9..=screen.height + 1e-9).contains(&y), "{y}");
            // Off the housing: the glass reaches into the notch's
            // rectangle only at its rounded lower corners.
            let n = screen.notch.unwrap();
            let lower = reach_of(screen.bezel.notch_corner, screen.scale);
            let inside = |lo: f64, hi: f64, v: f64| v > lo + 1e-9 && v < hi - 1e-9;
            let under = inside(n.left, n.right, x) && inside(0.0, n.depth - lower, y)
                || inside(n.left + lower, n.right - lower, x) && inside(0.0, n.depth, y);
            assert!(!under, "({x}, {y}) is under the notch");
        }
    }
}

#[test]
fn only_measured_panels_are_rounded() {
    assert_eq!(Bezel::of_builtin((3456, 2234), true), Bezel::MACBOOK_PRO_16);
    assert_eq!(Bezel::of_builtin((3024, 1964), true), Bezel::MACBOOK_PRO_14);
    // The same panels in a mode that ends below the notch.
    assert_eq!(Bezel::of_builtin((3456, 2234), false), Bezel::SQUARE);
    // A notched MacBook Air, and an older MacBook Pro without a notch.
    assert_eq!(Bezel::of_builtin((2560, 1664), true), Bezel::SQUARE);
    assert_eq!(Bezel::of_builtin((2880, 1800), false), Bezel::SQUARE);
}

#[test]
fn an_unmeasured_notch_is_a_square_cut() {
    let o = outline(Screen {
        bezel: Bezel::SQUARE,
        ..MACBOOK
    });
    assert_eq!(o.start, (0.0, 0.0));
    assert_eq!(
        ends(&o),
        [
            (771.0, 0.0),
            (771.0, 32.0),
            (956.0, 32.0),
            (956.0, 0.0),
            (1728.0, 0.0),
            (1728.0, 1117.0),
            (0.0, 1117.0),
            (0.0, 0.0),
        ]
    );
}

#[test]
fn a_notch_that_does_not_fit_is_left_out() {
    let screen = Screen {
        notch: Some(Notch {
            left: 20.0,
            right: 60.0,
            depth: 32.0,
        }),
        ..MACBOOK
    };
    let plain = Screen {
        notch: None,
        ..MACBOOK
    };
    assert_eq!(outline(screen), outline(plain));
}

/// The outline as a polygon, 64 chords a curve.
fn polygon(shape: &Outline) -> Vec<Point> {
    let mut at = shape.start;
    let mut out = vec![at];
    for seg in &shape.segments {
        match *seg {
            Segment::Line(end) => at = end,
            Segment::Curve(c1, c2, end) => {
                for i in 1..64 {
                    let t = f64::from(i) / 64.0;
                    let rest = 1.0 - t;
                    let bezier = |q0: f64, q1: f64, q2: f64, q3: f64| {
                        rest * rest * rest * q0
                            + 3.0 * rest * rest * t * q1
                            + 3.0 * rest * t * t * q2
                            + t * t * t * q3
                    };
                    out.push((
                        bezier(at.0, c1.0, c2.0, end.0),
                        bezier(at.1, c1.1, c2.1, end.1),
                    ));
                }
                at = end;
            }
        }
        out.push(at);
    }
    out
}

/// How far the outline runs past the glass at a point on the glass's
/// edge: positive when the point is inside the outline, so the outline
/// lies beyond it, over the bezel; negative for a gap.
fn past(p: Point, polygon: &[Point]) -> f64 {
    let mut distance = f64::INFINITY;
    let mut inside = false;
    for pair in polygon.windows(2) {
        let ((ax, ay), (bx, by)) = (pair[0], pair[1]);
        let (dx, dy) = (bx - ax, by - ay);
        let length = dx * dx + dy * dy;
        let t = if length > 0.0 {
            (((p.0 - ax) * dx + (p.1 - ay) * dy) / length).clamp(0.0, 1.0)
        } else {
            0.0
        };
        distance = distance.min((p.0 - ax - t * dx).hypot(p.1 - ay - t * dy));
        if (ay > p.1) != (by > p.1) && p.0 < ax + (p.1 - ay) / dy * dx {
            inside = !inside;
        }
    }
    if inside { distance } else { -distance }
}

#[test]
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "panel sizes are whole, positive points"
)]
fn the_outline_stays_on_the_bezel_arts_glass() {
    // Points on the glass's edge in Apple's bezel art, near the top
    // corners and the notch, against the outline at one point per
    // panel pixel, with the notch NSScreen reports. The outline may
    // cross the glass's edge by no more than 0.1 px, and leave no more
    // than 0.5 px of it bare: 0.7 px on the 14-inch panel, whose notch
    // in the art is 0.36 px shallower than NSScreen's 32 points.
    let panels = [
        (
            include_str!("../../testdata/bezel-16.txt"),
            (3456.0, 2234.0),
            (1542.0, 1912.0),
            0.5,
        ),
        (
            include_str!("../../testdata/bezel-14.txt"),
            (3024.0, 1964.0),
            (1326.0, 1696.0),
            0.7,
        ),
    ];
    for (art, (width, height), (left, right), most_gap) in panels {
        let screen = Screen {
            width,
            height,
            scale: 1.0,
            bezel: Bezel::of_builtin((width as u32, height as u32), true),
            notch: Some(Notch::from_areas(width, left, right, 64.0)),
        };
        let polygon = polygon(&outline(screen));
        let edge: Vec<Point> = art
            .lines()
            .filter(|l| !l.starts_with('#'))
            .map(|l| {
                let mut xy = l.split(' ').map(|v| v.parse::<f64>().unwrap());
                (xy.next().unwrap(), xy.next().unwrap())
            })
            .collect();
        assert!(edge.len() > 150);
        let (mut over, mut gap) = ((0.0, (0.0, 0.0)), (0.0, (0.0, 0.0)));
        for p in edge {
            let d = past(p, &polygon);
            if d > over.0 {
                over = (d, p);
            }
            if -d > gap.0 {
                gap = (-d, p);
            }
        }
        assert!(over.0 <= 0.1, "{width}: {over:?} past the glass");
        assert!(gap.0 <= most_gap, "{width}: {gap:?} of glass bare");
    }
}

#[test]
fn a_less_smoothed_top_corner_runs_past_the_glass() {
    // Smoothing 0.6, close to Apple's continuous corner, which the edge
    // used before, at the 39.75 px that fits the 16-inch top corner's
    // middle: the art's glass reaches the side later, so the outline
    // crosses its edge there.
    let screen = Screen {
        width: 3456.0,
        height: 2234.0,
        scale: 1.0,
        bezel: Bezel {
            top: Corner::new(39.75, 0.6),
            ..Bezel::SQUARE
        },
        notch: None,
    };
    let polygon = polygon(&outline(screen));
    let over = include_str!("../../testdata/bezel-16.txt")
        .lines()
        .filter(|l| !l.starts_with('#'))
        .map(|l| {
            let mut xy = l.split(' ').map(|v| v.parse::<f64>().unwrap());
            (xy.next().unwrap(), xy.next().unwrap())
        })
        .filter(|p| p.0 < 100.0)
        .map(|p| past(p, &polygon))
        .fold(0.0, f64::max);
    assert!(over > 0.3, "{over}");
}
