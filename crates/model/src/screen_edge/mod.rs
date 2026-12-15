//! The outline the Red Glow follows around a screen: the screen's
//! visible glass, square on an external display and on built-in panels
//! nobody has measured, and the measured shape on a notched `MacBook` Pro:
//! rounded top corners, square bottom corners, and a path around the
//! camera notch. Points are in points from the screen's top-left corner,
//! y down. No OS calls.
//!
//! The app strokes the outline at twice the edge's width and clips the
//! stroke to the outline, so the visible line lies wholly on the glass, its
//! outer side on the glass's edge, and keeps its width through every curve.
//! An inset path can't do that exactly: a curve offset by half a stroke is
//! no longer a cubic Bézier.
//!
//! macOS has no API for the glass's shape: `NSScreen` answers no corner
//! selector, and neither `IORegistry` nor `SkyLight` names one. The rounding
//! comes from fitting Apple's `MacBook` Pro bezel art (Apple Design
//! Resources), whose screen opening is the glass, pixel for pixel.
//!
//! Every corner is a smoothed corner, the construction Figma calls corner
//! smoothing: a circular arc of the corner's radius, shortened at both
//! ends, with a cubic Bézier from each end onto its edge. More smoothing
//! starts the curve farther along the edge and eases it in. Apple's
//! continuous corner, `SwiftUI`'s `RoundedRectangle(style: .continuous)`, is
//! close to 0.6. The bezel art's corners are not that curve: at the radius
//! that fits a top corner's middle, Apple's curve reaches the side sooner
//! than the glass does and runs 0.5 px past the glass's edge there.

#[cfg(not(test))]
use crate::prelude::*;
pub type Point = (f64, f64);

/// One corner's rounding, in the panel's own pixels, so it holds in every
/// display mode.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Corner {
    /// The radius of the corner's circular arc.
    pub radius: f64,
    /// 0 is a circular corner; 1 has no arc left, only the two easing
    /// curves. The curve reaches `(1 + smoothing) × radius` along each
    /// edge.
    pub smoothing: f64,
}

impl Corner {
    pub const SQUARE: Self = Self {
        radius: 0.0,
        smoothing: 0.0,
    };

    const fn new(radius: f64, smoothing: f64) -> Self {
        Self { radius, smoothing }
    }

    /// How far the curve reaches along each edge, per unit of radius.
    fn extent(self) -> f64 {
        1.0 + self.smoothing.clamp(0.0, 1.0)
    }

    /// The corner's cubic Béziers for a radius `radius`, as points (u, v):
    /// u along the edge the corner comes from, v along the edge it goes
    /// to, both from the corner's vertex. They start at (extent × radius,
    /// 0) and end at (0, extent × radius), mirror images about the
    /// diagonal.
    fn cubics(self, radius: f64) -> Vec<[Point; 3]> {
        let smooth = self.smoothing.clamp(0.0, 1.0);
        let reach = (1.0 + smooth) * radius;
        // The arc's sweep, and its chord along each axis.
        let arc = core::f64::consts::FRAC_PI_2 * (1.0 - smooth);
        let chord = (arc / 2.0).sin() * radius * core::f64::consts::SQRT_2;
        // The easing curve's last leg, which meets the arc on its tangent.
        let alpha = (core::f64::consts::FRAC_PI_2 - arc) / 2.0;
        let beta = core::f64::consts::FRAC_PI_4 * smooth;
        let ease = radius * (alpha / 2.0).tan() * beta.cos();
        let lift = ease * beta.tan();
        let step = (reach - chord - ease - lift) / 3.0;
        let twice = 2.0 * step;
        // Built along the incoming edge, x from where the curve leaves it
        // and y towards the outgoing edge, then turned into (u, v).
        let uv = |(along, across): Point| (reach - along, across);
        let arc_start = (twice + step + ease, lift);
        let arc_end = (arc_start.0 + chord, arc_start.1 + chord);
        let mut out = Vec::new();
        if twice + step + ease > 1e-12 {
            out.push([(twice, 0.0), (twice + step, 0.0), arc_start].map(uv));
        }
        if arc > 1e-12 {
            // One cubic per arc of at most 90°: its tangents' lengths are
            // 4/3 × tan(sweep / 4) radii.
            let centre = (reach - radius, radius);
            let tangent = |(along, across): Point| {
                (-(across - centre.1) / radius, (along - centre.0) / radius)
            };
            let handle = 4.0 / 3.0 * (arc / 4.0).tan() * radius;
            let (t0, t1) = (tangent(arc_start), tangent(arc_end));
            out.push(
                [
                    (arc_start.0 + handle * t0.0, arc_start.1 + handle * t0.1),
                    (arc_end.0 - handle * t1.0, arc_end.1 - handle * t1.1),
                    arc_end,
                ]
                .map(uv),
            );
        }
        if twice + step + ease > 1e-12 {
            let (along, across) = arc_end;
            out.push(
                [
                    (along + lift, across + ease),
                    (along + lift, across + step + ease),
                    (along + lift, across + twice + step + ease),
                ]
                .map(uv),
            );
        }
        out
    }
}

/// A built-in panel's rounding.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bezel {
    /// The glass's top corners.
    pub top: Corner,
    /// The glass's bottom corners.
    pub bottom: Corner,
    /// The notch's lower corners.
    pub notch_corner: Corner,
    /// Where the top edge turns down into the notch.
    pub notch_fillet: Corner,
}

impl Bezel {
    /// No rounding: an external display, and the fallback for a built-in
    /// panel without measured data. A guess larger than the real rounding
    /// would draw the line off the glass's edge where the panel is square;
    /// square corners on a rounded panel only lose the corner's tip under
    /// the bezel.
    pub const SQUARE: Self = Self {
        top: Corner::SQUARE,
        bottom: Corner::SQUARE,
        notch_corner: Corner::SQUARE,
        notch_fillet: Corner::SQUARE,
    };

    /// The 16-inch `MacBook` Pro (M1 Pro and later, 3456 × 2234 panel),
    /// fitted to its bezel art so the outline stays on the glass.
    pub const MACBOOK_PRO_16: Self = Self {
        top: Corner::new(39.2, 0.92),
        bottom: Corner::SQUARE,
        notch_corner: Corner::new(20.5, 0.5),
        notch_fillet: Corner::new(10.25, 0.6),
    };

    /// The 14-inch `MacBook` Pro (M1 Pro and later, 3024 × 1964 panel),
    /// fitted to its bezel art so the outline stays on the glass.
    pub const MACBOOK_PRO_14: Self = Self {
        top: Corner::new(39.2, 0.78),
        bottom: Corner::SQUARE,
        notch_corner: Corner::new(21.0, 0.6),
        notch_fillet: Corner::new(9.25, 0.6),
    };

    /// The rounding of a built-in panel with `pixels` native pixels, wide
    /// and tall, on a screen that reports a notch or not. Keyed on the
    /// panel, which is what has the shape, rather than on `hw.model`, which
    /// changes every generation while the panels stay. A notched `MacBook`
    /// Pro in a mode that ends below the notch reports none: the screen's
    /// top then runs below the rounded corners, so it is square too.
    pub fn of_builtin(pixels: (u32, u32), notch: bool) -> Self {
        match (pixels, notch) {
            ((3456, 2234), true) => Self::MACBOOK_PRO_16,
            ((3024, 1964), true) => Self::MACBOOK_PRO_14,
            _ => Self::SQUARE,
        }
    }
}

/// The camera housing, from the screen's top-left corner: its left and
/// right sides and how far down it reaches.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Notch {
    pub left: f64,
    pub right: f64,
    pub depth: f64,
}

impl Notch {
    /// The notch between the screen's top-left area, which ends at
    /// `left`, and its top-right area, which starts at `right`, on a
    /// screen `width` points wide. `NSScreen` reports the areas in whole
    /// points, so a 185-point notch on a 1728-point screen ends the left
    /// area at 771 and starts the right one at 956, half a point left of
    /// the centre, while the bezel art of both `MacBook` Pros has the
    /// housing centred on the panel to a hundredth of a pixel. A notch
    /// within a point of the centre is the centred housing, as wide as
    /// reported.
    pub fn from_areas(width: f64, left: f64, right: f64, depth: f64) -> Self {
        let half = (right - left) / 2.0;
        let centre = width / 2.0;
        if (f64::midpoint(left, right) - centre).abs() <= 1.0 {
            Self {
                left: centre - half,
                right: centre + half,
                depth,
            }
        } else {
            Self { left, right, depth }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Screen {
    pub width: f64,
    pub height: f64,
    /// Panel pixels per point: the panel's native pixel width over the
    /// screen's width in points. 2 in a built-in display's default mode,
    /// 1.92 at 1800 points on a 3456-pixel panel.
    pub scale: f64,
    pub bezel: Bezel,
    pub notch: Option<Notch>,
}

/// One piece of an outline, from where the last one ended.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Segment {
    Line(Point),
    /// A cubic Bézier: two control points, then its end.
    Curve(Point, Point, Point),
}

/// A closed outline: `start`, then each segment in turn, the last ending
/// at `start`. Clockwise on screen.
#[derive(Clone, Debug, PartialEq)]
pub struct Outline {
    pub start: Point,
    pub segments: Vec<Segment>,
}

impl Outline {
    /// Every point that defines the outline: its start, and each segment's
    /// control points and end. Each curve lies within the hull of its
    /// points, so a region holding them all holds the outline.
    pub fn points(&self) -> impl Iterator<Item = Point> + '_ {
        core::iter::once(self.start).chain(self.segments.iter().flat_map(|s| match *s {
            Segment::Line(p) => vec![p],
            Segment::Curve(a, b, p) => vec![a, b, p],
        }))
    }
}

/// The edge of `screen`'s visible glass. Stroke it at twice the edge's
/// width, clipped to itself.
pub fn outline(screen: Screen) -> Outline {
    let (w, h) = (screen.width, screen.height);
    // Radii in points; a corner reaches at most half the shorter side.
    let fit = |c: Corner| Sized {
        shape: c,
        radius: (c.radius.max(0.0) / screen.scale).min(w.min(h) / 2.0 / c.extent()),
    };
    let (top, bottom) = (fit(screen.bezel.top), fit(screen.bezel.bottom));
    let mut path = Path::new((top.reach(), 0.0));
    if let Some((n, fillet, lower)) = notch(&screen, top.reach()) {
        path.corner((n.left, 0.0), (-1.0, 0.0), (0.0, 1.0), fillet);
        path.corner((n.left, n.depth), (0.0, -1.0), (1.0, 0.0), lower);
        path.corner((n.right, n.depth), (-1.0, 0.0), (0.0, -1.0), lower);
        path.corner((n.right, 0.0), (0.0, 1.0), (1.0, 0.0), fillet);
    }
    path.corner((w, 0.0), (-1.0, 0.0), (0.0, 1.0), top);
    path.corner((w, h), (0.0, -1.0), (-1.0, 0.0), bottom);
    path.corner((0.0, h), (1.0, 0.0), (0.0, -1.0), bottom);
    path.corner((0.0, 0.0), (0.0, 1.0), (1.0, 0.0), top);
    path.outline
}

/// A corner's shape with its radius in points.
#[derive(Clone, Copy)]
struct Sized {
    shape: Corner,
    radius: f64,
}

impl Sized {
    fn reach(self) -> f64 {
        self.radius * self.shape.extent()
    }
}

/// The notch with its fillets and lower corners in points, when it lies
/// within the top edge, clear of the top corners. Corners that don't fit
/// the housing shrink together.
fn notch(screen: &Screen, top_reach: f64) -> Option<(Notch, Sized, Sized)> {
    let n = screen.notch?;
    let sized = |c: Corner| Sized {
        shape: c,
        radius: c.radius.max(0.0) / screen.scale,
    };
    let (fillet, lower) = (
        sized(screen.bezel.notch_fillet),
        sized(screen.bezel.notch_corner),
    );
    let fits = n.depth > 0.0
        && n.left < n.right
        && n.left - fillet.reach() >= top_reach
        && n.right + fillet.reach() <= screen.width - top_reach
        && n.depth < screen.height / 2.0;
    if !fits {
        return None;
    }
    let shrink = (n.depth / (fillet.reach() + lower.reach())).min(1.0);
    let lower_reach = (lower.reach() * shrink).min((n.right - n.left) / 2.0);
    Some((
        n,
        Sized {
            radius: fillet.radius * shrink,
            ..fillet
        },
        Sized {
            radius: lower_reach / lower.shape.extent(),
            ..lower
        },
    ))
}

struct Path {
    outline: Outline,
    at: Point,
}

impl Path {
    fn new(start: Point) -> Self {
        Self {
            outline: Outline {
                start,
                segments: Vec::new(),
            },
            at: start,
        }
    }

    fn line(&mut self, p: Point) {
        if (p.0 - self.at.0).abs() > 1e-9 || (p.1 - self.at.1).abs() > 1e-9 {
            self.outline.segments.push(Segment::Line(p));
            self.at = p;
        }
    }

    /// A smoothed corner at `vertex`, coming in along the edge that runs
    /// from the vertex towards `from`, and leaving along the one towards
    /// `to`, both unit vectors. A zero radius is the vertex.
    fn corner(&mut self, vertex: Point, from: Point, to: Point, corner: Sized) {
        let at = |(u, v): Point| {
            (
                vertex.0 + u * from.0 + v * to.0,
                vertex.1 + u * from.1 + v * to.1,
            )
        };
        if corner.radius <= 0.0 {
            self.line(vertex);
            return;
        }
        self.line(at((corner.reach(), 0.0)));
        for [a, b, p] in corner.shape.cubics(corner.radius) {
            let p = at(p);
            self.outline.segments.push(Segment::Curve(at(a), at(b), p));
            self.at = p;
        }
    }
}

#[cfg(test)]
mod tests;
