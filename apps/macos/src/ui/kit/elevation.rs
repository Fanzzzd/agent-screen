//! Every shadow the app draws, by what casts it. The levels and the room
//! each needs are `agent_screen_model::elevation`'s: a margin or a parent
//! that leaves less cuts the blur off in a hard line.

use agent_screen_model::elevation::{self, Elevation};
use gpui::{BoxShadow, Hsla, point, px};

/// The shadows a surface at `level` casts.
fn shadows(level: Elevation) -> Vec<BoxShadow> {
    level
        .layers
        .iter()
        .map(|l| BoxShadow {
            color: gpui::black().opacity(l.opacity),
            offset: point(px(0.), px(l.drop)),
            blur_radius: px(l.blur),
            spread_radius: px(l.spread),
            inset: false,
        })
        .collect()
}

/// A window of its own that draws its surface's shadow in a transparent
/// margin around it (`native::own_shadow`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Panel {
    /// Floating above other apps' windows: the Viewer, Peek, the cards,
    /// the Input Bar.
    Floating,
    /// A menu that drops from a button: the Give menu.
    Popover,
}

impl Panel {
    fn level(self) -> Elevation {
        match self {
            Self::Floating => elevation::FLOATING,
            Self::Popover => elevation::POPOVER,
        }
    }

    /// The shadows the panel casts.
    pub(crate) fn shadows(self) -> Vec<BoxShadow> {
        shadows(self.level())
    }

    /// The room its window keeps around it for its shadow, top, left,
    /// bottom, right: the level's whole extent, so the window's edge never
    /// cuts the blur.
    pub(crate) fn margin(self) -> [f64; 4] {
        self.level().margin()
    }
}

/// A card lifted inside a window: a display tile while it is dragged. Its
/// parent leaves it `elevation::CARD.extent()` unclipped.
pub(crate) fn card() -> Vec<BoxShadow> {
    shadows(elevation::CARD)
}

/// A control raised off its track: a switch's knob, a chosen segment.
pub(crate) fn raised() -> Vec<BoxShadow> {
    shadows(elevation::RAISED)
}

/// How far a focus ring reaches outside its control.
pub(crate) const FOCUS_RING: f32 = 2.;

/// A keyboard focus ring of `color` around a control.
pub(crate) fn focus_ring(color: Hsla) -> BoxShadow {
    BoxShadow {
        color,
        offset: point(px(0.), px(0.)),
        blur_radius: px(0.),
        spread_radius: px(FOCUS_RING),
        inset: false,
    }
}

/// A line of `color`, `width` wide, just inside an element's edge. Drawn
/// inside the element, it needs no room around it.
pub(crate) fn inset_ring(color: Hsla, width: f32) -> BoxShadow {
    inset_glow(color, 0., width)
}

/// A glow of `color` inside an element's edge, blurred by `blur` and grown
/// by `spread`. Drawn inside the element, it needs no room around it.
pub(crate) fn inset_glow(color: Hsla, blur: f32, spread: f32) -> BoxShadow {
    BoxShadow {
        color,
        offset: point(px(0.), px(0.)),
        blur_radius: px(blur),
        spread_radius: px(spread),
        inset: true,
    }
}
