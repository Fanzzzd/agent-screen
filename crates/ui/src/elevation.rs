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

/// A floating panel surface whose shadow level comes from the domain model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Panel {
    /// Floating above other apps' windows: the Viewer, Peek, approval cards,
    /// the Input Bar.
    Floating,
    /// A menu that drops from a button.
    Popover,
}

impl Panel {
    const fn level(self) -> Elevation {
        match self {
            Self::Floating => elevation::FLOATING,
            Self::Popover => elevation::POPOVER,
        }
    }

    /// The shadows the panel casts.
    #[must_use]
    pub fn shadows(self) -> Vec<BoxShadow> {
        shadows(self.level())
    }

    /// The room its window keeps around it for its shadow, top, left,
    /// bottom, right: the level's whole extent, so the window's edge never
    /// cuts the blur.
    #[must_use]
    pub fn margin(self) -> [f64; 4] {
        self.level().margin()
    }
}

/// A card lifted inside a window: a display tile or grouped card.
#[must_use]
pub fn card() -> Vec<BoxShadow> {
    shadows(elevation::CARD)
}

/// A control raised off its track: a switch's knob, a chosen segment.
#[must_use]
pub fn raised() -> Vec<BoxShadow> {
    shadows(elevation::RAISED)
}

/// How far a focus ring reaches outside its control.
pub const FOCUS_RING: f32 = 2.;

/// A keyboard focus ring of `color` around a control.
#[must_use]
pub fn focus_ring(color: Hsla) -> BoxShadow {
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
#[must_use]
pub fn inset_ring(color: Hsla, width: f32) -> BoxShadow {
    inset_glow(color, 0., width)
}

/// A glow of `color` inside an element's edge, blurred by `blur` and grown
/// by `spread`. Drawn inside the element, it needs no room around it.
#[must_use]
pub fn inset_glow(color: Hsla, blur: f32, spread: f32) -> BoxShadow {
    BoxShadow {
        color,
        offset: point(px(0.), px(0.)),
        blur_radius: px(blur),
        spread_radius: px(spread),
        inset: true,
    }
}
