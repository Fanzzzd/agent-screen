//! What a loan's input means for the elements an agent numbered.

use super::{DirectAction, Plan};
use crate::keychord::{navigates, text_navigates};
use crate::numbers::Sent;

impl Plan {
    /// What it sends to its display: None where no input can show another
    /// view, and for an element's action, which `Sent::of_action` tells.
    pub fn sent(&self) -> Option<Sent> {
        match self {
            Self::Click(click) => Some(Sent::Click(click.at)),
            Self::Drag(_) | Self::MenuItem(_) => Some(Sent::Navigate),
            Self::Direct(direct) => direct.action.sent(),
        }
    }
}

impl DirectAction {
    fn sent(&self) -> Option<Sent> {
        let navigate = |yes: bool| yes.then_some(Sent::Navigate);
        match self {
            Self::Click { at, .. } => Some(Sent::Click(*at)),
            Self::Drag { .. } => Some(Sent::Navigate),
            Self::Scroll { .. } => Some(Sent::Scroll),
            Self::Type { text } => navigate(text_navigates(text)),
            Self::Key { chords, .. } => navigate(chords.iter().any(|c| navigates(*c))),
            Self::HoldKey { chord, .. } => navigate(navigates(*chord)),
            Self::Move { .. } | Self::Element { .. } => None,
        }
    }
}
