//! The Displays window: the user's own screens, drawn to scale without
//! Agent Displays or AeroSpace's closet, the side Agent Displays park on,
//! and what Universal Control has stored for another Mac.
//!
//! With two or more screens the user arranges them here, as in System
//! Settings > Displays > Arrange: a dragged screen snaps flush against
//! another (`display_drag`), dragging the menu bar to another screen makes
//! it the main display, and Apply moves the screens in one display
//! configuration, Agent Displays parked off the new arrangement in the
//! same one (`display::arrange`). Nothing moves before Apply.
//!
//! How to Fix maps what System Settings shows, hidden displays as grey
//! outlines, and opens Displays Settings on the user's click; the user
//! links the other Mac there. The window re-reads when it opens, when it
//! becomes key and after a display change, so it confirms the link once
//! the user is back.

mod arrange;
mod fix;
mod map;
mod previews;
mod snapshot;
#[cfg(test)]
mod tests;
mod text;

use self::arrange::Grab;
use self::map::Fit;
use self::previews::made_up;
use super::shell::{Shell, tell};
use super::theme;
use crate::i18n::t;
use crate::mac::uc::Snapshot;
use agent_screen_model::arrangement::{ParkSetting, Side};
use agent_screen_model::display_drag::{Draft, Tile};
use agent_screen_model::inventory::Inventory;
use agent_screen_model::model::DisplayId;
use agent_screen_model::uc::{self, Diagnosis};
use gpui::prelude::FluentBuilder;
use gpui::{
    AnyElement, Bounds, Context, CursorStyle, InteractiveElement, IntoElement, MouseButton,
    ParentElement, Pixels, Render, Role, SharedString, StatefulInteractiveElement, Styled, Task,
    WeakEntity, Window, div, px,
};
use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

pub(crate) use self::previews::PREVIEWS;
pub(crate) use self::snapshot::snapshot_json;

pub(crate) const WIDTH: f32 = 640.;
pub(crate) const HEIGHT: f32 = 548.;
/// After a display change, wait this long for the burst to settle, then
/// read once more later: change callbacks have lagged by 4 s.
const SETTLE: Duration = Duration::from_millis(300);
const LATE: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(250);

/// How the last Apply went.
#[derive(Clone, Debug, PartialEq)]
enum Applied {
    Done,
    Failed(String),
}

pub(crate) struct Displays {
    shell: WeakEntity<Shell>,
    snapshot: Option<Snapshot>,
    /// The made-up surface shown instead of a real read, if any.
    preview: Option<&'static str>,
    /// Whether How to Fix shows.
    fix: bool,
    /// Reads finished, for scripts.
    reads: u64,
    generation: u64,
    /// The arrangement the user is making.
    draft: Draft,
    /// The screen last pressed, which Set as Main applies to.
    selected: Option<DisplayId>,
    grab: Option<Grab>,
    /// The scale the canvas keeps while a drag is under way, so the screens
    /// don't rescale under the pointer.
    held_fit: Option<Fit>,
    /// The canvas's bounds in the window at the last paint.
    canvas_at: Rc<Cell<Option<Bounds<Pixels>>>>,
    applying: bool,
    applied: Option<Applied>,
    /// Applies finished, for scripts.
    applies: u64,
    /// The side setting and Universal Control's side, as the shell last
    /// told it (`set_park`).
    park_real: (ParkSetting, Option<Side>),
    _watch: Task<()>,
}

impl Displays {
    pub(crate) fn new(
        shell: WeakEntity<Shell>,
        preview: Option<&'static str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe_window_activation(window, |this: &mut Self, window, cx| {
            if window.is_window_active() {
                this.refresh(cx);
            }
        })
        .detach();
        let watch = cx.spawn(async move |this, cx| {
            let mut seen = crate::mac::cg::display_change_stamp();
            loop {
                cx.background_executor().timer(POLL).await;
                let stamp = crate::mac::cg::display_change_stamp();
                if stamp == seen {
                    continue;
                }
                // Wait until changes stop for SETTLE, then read, and once
                // more LATE after.
                seen = stamp;
                loop {
                    cx.background_executor().timer(SETTLE).await;
                    let now = crate::mac::cg::display_change_stamp();
                    if now == seen {
                        break;
                    }
                    seen = now;
                }
                if this.update(cx, Self::refresh).is_err() {
                    return;
                }
                cx.background_executor().timer(LATE).await;
                if this.update(cx, Self::refresh).is_err() {
                    return;
                }
            }
        });
        let mut this = Self {
            shell,
            snapshot: None,
            preview: None,
            fix: false,
            reads: 0,
            generation: 0,
            draft: Draft::new(Vec::new(), None),
            selected: None,
            grab: None,
            held_fit: None,
            canvas_at: Rc::new(Cell::new(None)),
            applying: false,
            applied: None,
            applies: 0,
            park_real: Default::default(),
            _watch: watch,
        };
        this.show(preview, cx);
        this
    }

    /// Show a made-up surface, or the real displays.
    pub(crate) fn show(&mut self, preview: Option<&'static str>, cx: &mut Context<Self>) {
        let switched = preview != self.preview;
        self.preview = preview;
        self.fix = preview == Some("displays-fix");
        if switched {
            self.draft = Draft::new(Vec::new(), None);
            self.selected = None;
            self.grab = None;
            self.held_fit = None;
            self.applied = None;
        }
        match preview.and_then(made_up) {
            Some(snapshot) => {
                self.generation += 1;
                self.take(snapshot);
                self.reads += 1;
                cx.notify();
            }
            None => self.refresh(cx),
        }
    }

    /// A new snapshot: the draft follows it unless the user changed it.
    fn take(&mut self, snapshot: Snapshot) {
        let (tiles, main) = live_tiles(&snapshot.inventory);
        self.draft.update_live(tiles, main);
        if self
            .selected
            .is_some_and(|id| self.draft.rect(id).is_none())
        {
            self.selected = None;
        }
        self.snapshot = Some(snapshot);
    }

    /// Read the displays and the stored link off the main thread. A
    /// preview keeps its made-up data.
    pub(crate) fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.preview.is_some() {
            return;
        }
        self.generation += 1;
        let generation = self.generation;
        let names = crate::mac::native::screen_names();
        cx.spawn(async move |this, cx| {
            let snapshot = cx
                .background_executor()
                .spawn(async move { crate::mac::uc::snapshot(&names) })
                .await;
            this.update(cx, |d, cx| {
                if d.generation == generation {
                    // A repaired link shows its confirmation, not the card.
                    if !snapshot.diagnoses.iter().any(Diagnosis::needs_fix) {
                        d.fix = false;
                    }
                    // Auto follows what this read found at once.
                    let recommended = crate::park_side::recommended_in(&snapshot.diagnoses);
                    tell(&d.shell, cx, move |shell, cx| {
                        shell.uc_read(recommended, cx);
                    });
                    // A drag under way keeps its draft; the read lands after.
                    if d.grab.is_none() {
                        d.take(snapshot);
                    } else {
                        d.snapshot = Some(snapshot);
                    }
                    d.reads += 1;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn set_fix(&mut self, fix: bool, cx: &mut Context<Self>) {
        self.fix = fix;
        cx.notify();
    }

    /// The shell's side setting and Universal Control's side changed.
    pub(crate) fn set_park(&mut self, park: (ParkSetting, Option<Side>), cx: &mut Context<Self>) {
        if self.park_real != park {
            self.park_real = park;
            cx.notify();
        }
    }

    /// The side setting and Universal Control's side: made up for a
    /// preview, so it shows the same on every Mac.
    fn park(&self) -> (ParkSetting, Option<Side>) {
        if self.preview.is_some() {
            let recommended = self
                .snapshot
                .as_ref()
                .and_then(|s| uc::recommended_side(&s.diagnoses));
            let setting = ParkSetting {
                side: recommended.unwrap_or_default(),
                ..ParkSetting::default()
            };
            return (setting, recommended);
        }
        self.park_real
    }

    /// The side a Park on … button offers: the side away from the linked
    /// Mac when the user's own pick is the peer's side, else the side away
    /// from an Agent Display holding an edge with no link.
    fn park_offer(&self, park: (ParkSetting, Option<Side>)) -> Option<Side> {
        let (setting, recommended) = park;
        setting.conflict(recommended).or_else(|| {
            self.snapshot
                .as_ref()?
                .diagnoses
                .iter()
                .find_map(Diagnosis::park_instead)
                .filter(|side| *side != setting.side)
        })
    }
}

/// The user's screens as the editor takes them: one tile per mirror set,
/// awake ones only, and the main display.
fn live_tiles(inventory: &Inventory) -> (Vec<Tile>, Option<DisplayId>) {
    let tiles = inventory.ui_tiles();
    let main = tiles.iter().find(|t| t.main).map(|t| t.display.id());
    (
        tiles
            .iter()
            .filter(|t| t.active)
            .map(|t| Tile {
                id: t.display.id(),
                rect: t.bounds,
            })
            .collect(),
        main,
    )
}

impl Render for Displays {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme::theme(window);
        let snapshot = self.snapshot.clone();
        let body: AnyElement = match &snapshot {
            None => div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_color(theme.secondary)
                .child(t("Reading displays…", "正在读取显示器…"))
                .into_any_element(),
            Some(s) if self.fix => self.fix_card(s, &theme, cx).into_any_element(),
            Some(s) => self.overview(s, &theme, cx).into_any_element(),
        };
        let dragging = self.grab.is_some_and(|g| g.moved);
        div()
            .id("displays-window")
            .role(Role::Group)
            .aria_label(SharedString::from(t("Displays", "显示器")))
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.card)
            .text_color(theme.label)
            .px(px(24.))
            .pt(px(36.))
            .pb(px(18.))
            .gap(px(10.))
            .when(dragging, |d| d.cursor(CursorStyle::ClosedHand))
            .on_mouse_move(cx.listener(|this, e: &gpui::MouseMoveEvent, _, cx| {
                let at = (f32::from(e.position.x), f32::from(e.position.y));
                this.pointer_moved(at, e.pressed_button == Some(MouseButton::Left), cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.release(cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.release(cx)),
            )
            .child(body)
    }
}
