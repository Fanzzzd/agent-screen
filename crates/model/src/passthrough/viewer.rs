//! The painted picture and its ownership change independently. A frame
//! read from the window server can refresh only the paint it started on.

use super::{DisplayId, Geometry, Holder, Input, Leave, Rect, State, on_picture};
use crate::host::HashMap;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Picture {
    pub window: u32,
    pub frame: Rect,
    /// Top-left offset and size in window points.
    pub content: [f64; 4],
    pub menu_height: f64,
    pub display: DisplayId,
    pub blocked: bool,
}

impl Picture {
    pub fn rect(self) -> Rect {
        let [x, y, w, h] = self.content;
        Rect::new(self.frame.x + x, self.frame.y + y, w, h)
    }

    pub fn native_geometry(self, display: Rect) -> Geometry {
        Geometry {
            picture: self.rect(),
            display,
        }
        .below_menu(self.menu_height)
    }

    /// A move preserves the painted content. A resize needs another paint.
    pub fn at_frame(self, frame: Rect) -> Option<Self> {
        ((frame.width - self.frame.width).abs() < 1.0
            && (frame.height - self.frame.height).abs() < 1.0)
            .then_some(Self { frame, ..self })
    }
}

#[derive(Clone, Copy)]
pub enum Blocker {
    GiveMenu,
    Modal,
}

#[derive(Default)]
pub struct Viewer {
    picture: Option<Picture>,
    holders: HashMap<DisplayId, Holder>,
    menu: bool,
    modal: bool,
}

impl Viewer {
    pub fn picture(&self) -> Option<Picture> {
        self.picture
    }

    pub fn displays(&self) -> &HashMap<DisplayId, Holder> {
        &self.holders
    }

    pub fn holder(&self) -> Holder {
        self.picture
            .filter(|p| !p.blocked && !self.menu && !self.modal)
            .and_then(|p| self.holders.get(&p.display).copied())
            .unwrap_or(Holder::Blocked)
    }

    pub fn candidate(&self, input: Option<Input>) -> Option<Picture> {
        self.picture.filter(|_| self.holder().accepts(input))
    }

    pub fn block(&mut self, blocker: Blocker, open: bool) -> Option<Leave> {
        match blocker {
            Blocker::GiveMenu => self.menu = open,
            Blocker::Modal => self.modal = open,
        }
        open.then_some(Leave::NotOperable)
    }

    /// Neither the new owner nor the new aspect ratio is usable until
    /// the corresponding paint arrives.
    pub fn paint(
        &mut self,
        state: State,
        picture: Option<Picture>,
        held: bool,
        bounds: impl FnOnce(DisplayId) -> Rect,
    ) -> Option<Leave> {
        let old = core::mem::replace(&mut self.picture, picture);
        let State::On { display, drawn } = state else {
            return None;
        };
        match picture {
            None => Some(Leave::ViewerCollapsed),
            Some(p) if p.display != display => Some(Leave::ViewerSwitched),
            Some(_) if !self.holder().operable() => Some(Leave::NotOperable),
            Some(p) if held && old.map(Picture::rect) != Some(p.rect()) => {
                Some(Leave::ViewerCollapsed)
            }
            Some(p) => (!on_picture(drawn, p.native_geometry(bounds(display)).picture))
                .then_some(Leave::ViewerCollapsed),
        }
    }

    pub fn publish(&mut self, state: State, holders: HashMap<DisplayId, Holder>) -> Option<Leave> {
        let old = core::mem::replace(&mut self.holders, holders);
        let id = state.display()?;
        match (old.get(&id), self.holders.get(&id)) {
            (_, None) => Some(Leave::DisplayEnded),
            (Some(Holder::Review), Some(Holder::Review)) => None,
            (_, Some(Holder::Review)) => Some(Leave::DisplayEnded),
            (Some(Holder::Takeover), Some(Holder::Live)) => Some(Leave::TakeoverEnded),
            _ => None,
        }
    }

    pub fn hand_back(&mut self, state: State, display: DisplayId) -> Option<Leave> {
        self.holders.remove(&display);
        (state.display() == Some(display)).then_some(Leave::TakeoverEnded)
    }
}
