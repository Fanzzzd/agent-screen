//! How high a surface sits above what is behind it, as the shadows it
//! casts, and the room each shadow needs around the surface.
//!
//! The renderer draws a shadow as a Gaussian blur of the surface's
//! rounded rectangle, with `blur` as the Gaussian's standard deviation σ
//! (Evan Wallace's closed form, as GPUI's Metal shader draws it). Its quad
//! ends 3σ past the shape, where the Gaussian holds 0.13 % of its peak and
//! no shadow here reaches 1/255. A window edge or a clipping parent closer
//! than that cuts the blur off while it is still visible: a hard line where
//! a shadow should fade out. Every margin around a shadowed surface comes
//! from `Elevation::extent`, so nothing cuts it.
//!
//! Each level is a contact shadow, tight and dark, that seats the surface,
//! and an ambient one, wide and soft, that lifts it, as macOS draws a
//! window's shadow. Nothing here touches the OS.

/// One shadow: black at `opacity`, moved down `drop` points, blurred with
/// a standard deviation of `blur` points, grown by `spread` points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layer {
    pub opacity: f32,
    pub drop: f32,
    pub blur: f32,
    pub spread: f32,
}

/// A level of elevation: the shadows a surface at it casts, all outside it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Elevation {
    pub layers: &'static [Layer],
}

const fn layer(opacity: f32, drop: f32, blur: f32) -> Layer {
    Layer {
        opacity,
        drop,
        blur,
        spread: 0.,
    }
}

/// How far the renderer draws a blur past its shape, in standard deviations.
pub const TAIL_SIGMAS: f32 = 3.;

/// A control raised off its track: a switch's knob, a chosen segment.
pub const RAISED: Elevation = Elevation {
    layers: &[layer(0.10, 0.5, 0.5), layer(0.16, 1., 1.5)],
};

/// A card lifted inside a window: a display tile while it is dragged, the
/// menu bar on its way to another screen. Small enough for the room the
/// Displays map leaves inside its clipping well.
pub const CARD: Elevation = Elevation {
    layers: &[layer(0.12, 1., 1.), layer(0.22, 3., 4.)],
};

/// A menu that drops from a button: the Give menu.
pub const POPOVER: Elevation = Elevation {
    layers: &[layer(0.14, 1., 1.), layer(0.22, 6., 12.)],
};

/// A panel floating above other apps' windows: the Viewer, Peek, the Help
/// Card and the other cards, the Input Bar.
pub const FLOATING: Elevation = Elevation {
    layers: &[layer(0.14, 1., 1.), layer(0.26, 12., 20.)],
};

/// The room each side of a surface takes for a shadow: top, left, bottom,
/// right, in points, the order `native::own_shadow` takes a margin in.
pub type Extent = [f64; 4];

impl Layer {
    /// How far this shadow reaches past the surface, top, left, bottom,
    /// right: its tail, less the drop above the surface and plus it below.
    #[must_use]
    pub fn reach(self) -> [f32; 4] {
        let tail = TAIL_SIGMAS * self.blur + self.spread;
        [tail - self.drop, tail, tail + self.drop, tail].map(|side| side.max(0.))
    }
}

impl Elevation {
    /// The room each side needs so no edge cuts any of the level's
    /// shadows, in whole points.
    #[must_use]
    pub fn extent(self) -> Extent {
        let mut extent = [0.0_f32; 4];
        for layer in self.layers {
            for (side, reach) in extent.iter_mut().zip(layer.reach()) {
                *side = side.max(reach);
            }
        }
        extent.map(|side| f64::from(side.ceil()))
    }

    /// The transparent margin a window keeps around a surface at this
    /// level, where the app draws the surface's shadow: its extent.
    #[must_use]
    pub fn margin(self) -> Extent {
        self.extent()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEVELS: [(&str, Elevation); 4] = [
        ("raised", RAISED),
        ("card", CARD),
        ("popover", POPOVER),
        ("floating", FLOATING),
    ];

    /// A Gaussian's tail past `distance` from a straight edge: the share of
    /// the shadow's opacity there, the complementary error function over two.
    fn tail(distance: f64, sigma: f64) -> f64 {
        // Abramowitz and Stegun 7.1.26, good to 1.5e-7.
        let x = distance / (sigma * std::f64::consts::SQRT_2);
        let t = 1. / (1. + 0.327_591_1 * x.abs());
        let poly = t
            * (0.254_829_592
                + t * (-0.284_496_736
                    + t * (1.421_413_741 + t * (-1.453_152_027 + t * 1.061_405_429))));
        let erfc = poly * (-x * x).exp();
        let erfc = if x >= 0. { erfc } else { 2. - erfc };
        erfc / 2.
    }

    fn same(a: [f64; 4], b: [f64; 4]) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-6)
    }

    #[test]
    fn the_floating_margin_holds_the_whole_blur() {
        // The ambient layer: 3 × 20 = 60 to the sides, 12 less above and
        // 12 more below.
        assert!(same(FLOATING.extent(), [48., 60., 72., 60.]));
        assert!(same(FLOATING.margin(), FLOATING.extent()));
        assert!(same(POPOVER.extent(), [30., 36., 42., 36.]));
        assert!(same(CARD.extent(), [9., 12., 15., 12.]));
        assert!(same(RAISED.extent(), [4., 5., 6., 5.]));
    }

    #[test]
    fn every_margin_holds_its_levels_extent() {
        for (name, level) in LEVELS {
            let (margin, extent) = (level.margin(), level.extent());
            for side in 0..4 {
                assert!(margin[side] >= extent[side], "{name}: side {side}");
            }
            for layer in level.layers {
                for (side, reach) in layer.reach().into_iter().enumerate() {
                    assert!(margin[side] >= f64::from(reach), "{name}: side {side}");
                }
            }
        }
    }

    /// The most black any of `level`'s layers leaves past `margin`, on any
    /// side: each layer's shape is the surface grown by its spread and
    /// moved down by its drop.
    fn left_over(level: Elevation, [top, left, bottom, right]: Extent) -> f64 {
        let mut most: f64 = 0.;
        for layer in level.layers {
            let sigma = f64::from(layer.blur);
            let (opacity, drop) = (f64::from(layer.opacity), f64::from(layer.drop));
            let spread = f64::from(layer.spread);
            for distance in [top + drop, left, bottom - drop, right] {
                most = most.max(opacity * tail(distance - spread, sigma));
            }
        }
        most
    }

    #[test]
    fn at_its_margin_no_shadow_is_left_to_see() {
        // Past the margin the shadow is under a 1/255 step, on every side.
        for (name, level) in LEVELS {
            let left = left_over(level, level.margin());
            assert!(left < 1. / 255., "{name}: {left}");
        }
    }

    #[test]
    fn a_spread_widens_the_margin_by_itself() {
        const SPREAD: Elevation = Elevation {
            layers: &[Layer {
                opacity: 0.3,
                drop: 2.,
                blur: 4.,
                spread: 8.,
            }],
        };
        assert!(same(SPREAD.extent(), [18., 20., 22., 20.]));
        assert!(left_over(SPREAD, SPREAD.margin()) < 1. / 255.);
        // A margin that forgot the spread would cut the blur at 1σ.
        let short = SPREAD.margin().map(|side| side - 8.);
        assert!(left_over(SPREAD, short) > 0.04);
    }

    #[test]
    fn the_old_panel_margin_cut_its_shadow_where_it_still_showed() {
        // The old floating margin, 8 above, 28 each side and 40 below, cut
        // its 28-point blur, dropped 10, at 1σ to the sides: 4.4 % black
        // left at the side edges, 4.0 % at the bottom and 7.3 % at the top,
        // a visible line, as the owner saw.
        let side = 0.28 * tail(28., 28.);
        let bottom = 0.28 * tail(40. - 10., 28.);
        let top = 0.28 * tail(8. + 10., 28.);
        assert!(side > 0.04, "{side}");
        assert!(bottom > 0.035, "{bottom}");
        assert!(top > 0.07, "{top}");
    }

    #[test]
    fn a_layer_reaches_less_above_and_more_below_by_its_drop() {
        let l = layer(0.2, 4., 2.);
        assert!(same(l.reach().map(f64::from), [2., 6., 10., 6.]));
        // A drop past the tail leaves nothing above.
        assert!(same(
            layer(0.2, 10., 2.).reach().map(f64::from),
            [0., 6., 16., 6.]
        ));
    }
}
