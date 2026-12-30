//! The Agent Displays to the right of the Viewer's picture, as Peek lists them.

mod tiles;

use super::{HeaderButton, Viewer};
use crate::model::DisplayId;
use crate::ui::peek;
use crate::ui::shell::thumbnail_pixels;
use agent_screen_store::records::ViewerSidebar;
use gpui::{Context, ScrollHandle};
use std::collections::HashMap;

const WIDTH: f32 = 184.;

#[derive(Default)]
pub(super) struct Sidebar {
    /// The displays it lists: none while it is hidden.
    displays: Vec<DisplayId>,
    counts: HashMap<DisplayId, usize>,
    scroll: ScrollHandle,
    /// There is another display to switch to, listed or folded away.
    switches: bool,
    folded: bool,
}

impl Sidebar {
    pub(super) fn load() -> Self {
        Self {
            folded: crate::state::store()
                .get::<ViewerSidebar>()
                .is_some_and(|kept| kept.folded),
            ..Self::default()
        }
    }

    /// Whether its tiles, each with its own Close, are in view.
    pub(super) fn shows(&self) -> bool {
        !self.displays.is_empty()
    }

    pub(super) fn switches(&self) -> bool {
        self.switches
    }

    pub(super) fn lists(&self, id: DisplayId) -> bool {
        self.displays.contains(&id)
    }
}

impl Viewer {
    pub(crate) fn sidebar_debug(&self) -> serde_json::Value {
        serde_json::json!({
            "displays": self.sidebar.displays,
            "switches": self.sidebar.switches,
            "folded": self.sidebar.folded,
        })
    }

    /// The center of a display's tile as last painted, in points from the
    /// window's top-left corner, while it is scrolled into view.
    pub(crate) fn sidebar_tile(&self, id: DisplayId) -> Option<(f64, f64)> {
        let Sidebar {
            displays, scroll, ..
        } = &self.sidebar;
        let index = displays.iter().position(|&listed| listed == id)?;
        let at = scroll.bounds_for_item(index)?.center() + scroll.offset();
        scroll
            .bounds()
            .contains(&at)
            .then(|| (f64::from(at.x), f64::from(at.y)))
    }

    /// The center of a header button, while the header shows it.
    pub(crate) fn header_button(&self, button: HeaderButton) -> Option<(f64, f64)> {
        let shown = match button {
            HeaderButton::Close => !self.sidebar.shows(),
            HeaderButton::Sidebar => self.sidebar.switches(),
        };
        let at = button.bounds().filter(|_| shown)?.center();
        Some((f64::from(at.x), f64::from(at.y)))
    }

    /// The center of that tile's Close.
    pub(crate) fn sidebar_tile_close(&self, id: DisplayId) -> Option<(f64, f64)> {
        self.sidebar_tile(id)?;
        let index = self.sidebar.displays.iter().position(|&d| d == id)?;
        let scroll = &self.sidebar.scroll;
        let tile = scroll.bounds_for_item(index)?;
        let at = tile.top_right() + scroll.offset();
        let inset = f64::from(tiles::PAD) + 15.;
        Some((f64::from(at.x) - inset, f64::from(at.y) + inset))
    }

    pub(crate) fn sidebar_width(&self) -> f64 {
        if self.sidebar.displays.is_empty() {
            0.
        } else {
            f64::from(WIDTH)
        }
    }

    pub(crate) fn count_sidebar(
        &mut self,
        counts: &HashMap<DisplayId, usize>,
        cx: &mut Context<Self>,
    ) {
        if self.sidebar.counts != *counts {
            self.sidebar.counts.clone_from(counts);
            cx.notify();
        }
    }

    /// List the displays while there is one to switch to. Returns how much
    /// wider the sidebar got.
    pub(crate) fn sync_sidebar(&mut self, cx: &mut Context<Self>) -> f64 {
        let mut displays = peek::ordered(self.core.read(cx));
        if self
            .display
            .is_none_or(|shown| displays.iter().all(|&id| id == shown))
        {
            displays.clear();
        }
        if self.sidebar.switches == displays.is_empty() {
            self.sidebar.switches = !displays.is_empty();
            cx.notify();
        }
        if self.sidebar.folded {
            displays.clear();
        }
        self.list_in_sidebar(displays, cx)
    }

    /// Fold the sidebar away or bring it back, now and after a restart.
    /// Returns how much wider the sidebar got.
    pub(crate) fn toggle_sidebar(&mut self, cx: &mut Context<Self>) -> f64 {
        let folded = !self.sidebar.folded;
        self.sidebar.folded = folded;
        crate::state::store().put(&ViewerSidebar { folded });
        self.sync_sidebar(cx)
    }

    /// Returns how much wider the sidebar got.
    pub(crate) fn hide_sidebar(&mut self, cx: &mut Context<Self>) -> f64 {
        self.list_in_sidebar(Vec::new(), cx)
    }

    fn list_in_sidebar(&mut self, displays: Vec<DisplayId>, cx: &mut Context<Self>) -> f64 {
        if self.sidebar.displays == displays {
            return 0.;
        }
        let before = self.sidebar_width();
        let old = std::mem::replace(&mut self.sidebar.displays, displays);
        let new = &self.sidebar.displays;
        let core = self.core.read(cx);
        let wanted: Vec<_> = new
            .iter()
            .filter(|id| !old.contains(id))
            .filter_map(|&id| {
                let display = core.displays.get(id)?;
                Some((id, thumbnail_pixels((display.width, display.height))))
            })
            .collect();
        self.streams.update(cx, |streams, cx| {
            for id in old.into_iter().filter(|id| !new.contains(id)) {
                if streams.latest(id).is_some() {
                    streams.want(id, "sidebar", 0, (0, 0), cx);
                }
            }
            for (id, pixels) in wanted {
                streams.want(id, "sidebar", peek::THUMB_FPS, pixels, cx);
            }
        });
        cx.notify();
        self.sidebar_width() - before
    }
}
