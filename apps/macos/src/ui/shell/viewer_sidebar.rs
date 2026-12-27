//! The Viewer's card as its sidebar comes, goes and folds away.

use super::viewer_ops::bounds;
use super::{Shell, differs, rect};
use crate::mac::{native, viewer_input};
use crate::model::{DisplayId, Rect};
use crate::ui::viewer::{HeaderButton, MIN_HEIGHT, MIN_WIDTH, Viewer};
use agent_screen_model::viewer_frame::{self, ResizeLimits};
use gpui::{App, Context};
use objc2::rc::Retained;
use objc2_app_kit::NSWindow;
use objc2_foundation::NSRect;
use std::time::Instant;

/// What the Shell remembers of the Viewer's card.
#[derive(Default)]
pub(super) struct Kept {
    /// Where the card rests, so it comes back where the user dragged it.
    pub(super) resting: Option<NSRect>,
    folded: Option<Folded>,
    /// The display the user is closing, and the one beside it, which the
    /// Viewer shows next.
    pub(super) next: Option<(DisplayId, DisplayId)>,
}

/// The card with the sidebar folded away, and the one it came from.
#[derive(Clone, Copy)]
struct Folded {
    card: Rect,
    from: Rect,
}

impl Folded {
    /// The card to go back to, unless `card` has moved or changed size since.
    fn undo(self, card: Rect) -> Option<Rect> {
        let same = !differs(card.x, self.card.x)
            && !differs(card.y, self.card.y)
            && !differs(card.width, self.card.width)
            && !differs(card.height, self.card.height);
        same.then_some(self.from)
    }
}

/// What a test clicks in the open Viewer.
#[derive(Clone, Copy)]
pub(crate) enum Pick {
    Tile(DisplayId),
    TileClose(DisplayId),
    Header(HeaderButton),
}

impl Shell {
    /// Queue a click in the Viewer without moving the pointer.
    pub(crate) fn debug_viewer_pick(&self, pick: Pick, cx: &App) -> Result<(), String> {
        let Some((viewer, window)) = &self.viewer else {
            return Err("no Viewer".into());
        };
        if !self.viewer_open || Instant::now() < self.viewer_settled_at {
            return Err("the Viewer is not open and settled".into());
        }
        let viewer = viewer.read(cx).map_err(|error| error.to_string())?;
        let at = match pick {
            Pick::Tile(id) => viewer.sidebar_tile(id),
            Pick::TileClose(id) => viewer.sidebar_tile_close(id),
            Pick::Header(button) => viewer.header_button(button),
        }
        .ok_or("the Viewer shows no such control")?;
        native::post_click(window, at)
    }

    pub(super) fn sidebar_width(&self, cx: &App) -> f64 {
        self.viewer
            .as_ref()
            .and_then(|(viewer, _)| viewer.read(cx).ok())
            .map_or(0., Viewer::sidebar_width)
    }

    /// Show the sidebar while the open Viewer has another display to switch
    /// to. A change during the opening animation waits for the next recount.
    pub(super) fn sync_sidebar(&mut self, cx: &mut Context<Self>) {
        let Some((viewer, window)) = self.settled_viewer() else {
            return;
        };
        let Ok(grown) = viewer.update(cx, |viewer, _, cx| viewer.sync_sidebar(cx)) else {
            return;
        };
        if !differs(grown, 0.) {
            return;
        }
        let card = bounds(native::frame(&window));
        if let Some(visible) = self.room_around(card) {
            let fit = viewer_frame::with_sidebar_change(card, visible, grown);
            self.place_card(&window, fit);
        }
    }

    /// Fold the sidebar away, for a bigger picture, or bring it back.
    pub(crate) fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        let Some((viewer, window)) = self.settled_viewer() else {
            return;
        };
        let Ok((grown, size)) = viewer.update(cx, |viewer, _, cx| {
            (viewer.toggle_sidebar(cx), viewer.last_size)
        }) else {
            return;
        };
        if !differs(grown, 0.) {
            return;
        }
        let card = bounds(native::frame(&window));
        let Some(visible) = self.room_around(card) else {
            return;
        };
        let aspect = size.0 / size.1;
        let undo = self
            .viewer_kept
            .folded
            .take()
            .and_then(|folded| folded.undo(card));
        let fit = if grown < 0. {
            let fit = viewer_frame::with_sidebar_folded(card, visible, -grown, aspect);
            self.viewer_kept.folded = Some(Folded {
                card: fit,
                from: card,
            });
            fit
        } else if let Some(from) = undo {
            from.kept_inside(&visible)
        } else {
            let limits = ResizeLimits {
                minimum: (MIN_WIDTH, MIN_HEIGHT),
                aspect,
            };
            viewer_frame::with_sidebar_unfolded(card, visible, grown, limits)
        };
        self.place_card(&window, fit);
        self.want_picture((fit.width, fit.height), cx);
    }

    /// The Viewer, while it is open on a display and no animation moves it.
    fn settled_viewer(&self) -> Option<(gpui::WindowHandle<Viewer>, Retained<NSWindow>)> {
        let settled = self.viewer_open
            && self.viewer_display.is_some()
            && Instant::now() >= self.viewer_settled_at;
        self.viewer.clone().filter(|_| settled)
    }

    fn room_around(&self, card: Rect) -> Option<Rect> {
        viewer_frame::visible_around(card, &self.viewer_screens())
            .or_else(|| self.host_screen().map(|(_, visible)| bounds(visible)))
    }

    fn place_card(&mut self, window: &Retained<NSWindow>, card: Rect) {
        viewer_input::finish_resize();
        let frame = rect(card.x, card.y, card.width, card.height);
        self.viewer_kept.resting = Some(frame);
        native::set_frame_later(window, frame);
    }
}
