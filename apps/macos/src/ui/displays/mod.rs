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
mod motion;
mod parking;
mod previews;
mod snapshot;
#[cfg(test)]
mod tests;
mod text;

use self::arrange::Grab;
use self::previews::made_up;
use super::shell::{Shell, tell};
use super::theme;
use crate::i18n::t;
use crate::mac::uc::Snapshot;
use agent_screen_model::arrangement::{ParkSetting, Side};
use agent_screen_model::display_drag::{Draft, Layouts, Tile};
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
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Desktop,
    Metadata,
    Example(&'static str),
}

impl Source {
    fn for_open(preview: Option<&'static str>, user_opened: bool) -> Self {
        match preview {
            Some(name) => Self::Example(name),
            None if user_opened => Self::Desktop,
            None => Self::Metadata,
        }
    }

    fn example(self) -> Option<&'static str> {
        match self {
            Self::Example(name) => Some(name),
            Self::Desktop | Self::Metadata => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Desktop => "desktop",
            Self::Metadata => "metadata",
            Self::Example(_) => "example",
        }
    }
}

#[derive(Clone, Copy)]
struct PreviewPublish {
    source: Source,
    generation: u64,
    request: u64,
    snapshot: crate::mac::cg::DisplayChangeState,
    captured: crate::mac::cg::DisplayChangeState,
    current: crate::mac::cg::DisplayChangeState,
    locked: bool,
}

impl PreviewPublish {
    fn allowed(self) -> bool {
        self.source == Source::Desktop
            && self.generation == self.request
            && !self.snapshot.reconfiguring
            && self.captured == self.snapshot
            && self.current == self.captured
            && !self.locked
    }
}

pub(crate) struct Displays {
    shell: WeakEntity<Shell>,
    snapshot: Option<Snapshot>,
    source: Source,
    pictures: HashMap<DisplayId, Arc<gpui::Image>>,
    /// Whether How to Fix shows.
    fix: bool,
    /// Reads finished, for scripts.
    reads: u64,
    generation: u64,
    /// The arrangement the user is making.
    draft: Draft,
    layouts: Layouts,
    show_targets: bool,
    /// The screen last pressed, which Set as Main applies to.
    selected: Option<DisplayId>,
    grab: Option<Grab>,
    motion: motion::Motion,
    /// The canvas's bounds in the window at the last paint.
    canvas_at: Rc<Cell<Option<Bounds<Pixels>>>>,
    applying: bool,
    applied: Option<Applied>,
    /// Applies finished, for scripts.
    applies: u64,
    /// The side setting and Universal Control's side, as the shell last
    /// told it (`set_park`).
    park_real: (ParkSetting, Option<Side>),
    preview_side: Option<Side>,
    _watch: Task<()>,
}

impl Displays {
    pub(crate) fn new(
        shell: WeakEntity<Shell>,
        preview: Option<&'static str>,
        desktops: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.on_release(|this: &mut Self, cx| this.clear_pictures(cx))
            .detach();
        cx.observe_window_activation(window, |this: &mut Self, window, cx| {
            if window.is_window_active() {
                this.refresh(cx);
            } else {
                this.cancel_pointer_drag(cx);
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
            source: Source::Metadata,
            pictures: HashMap::new(),
            fix: false,
            reads: 0,
            generation: 0,
            draft: Draft::new(Vec::new(), None),
            layouts: Layouts::default(),
            show_targets: false,
            selected: None,
            grab: None,
            motion: motion::Motion::default(),
            canvas_at: Rc::new(Cell::new(None)),
            applying: false,
            applied: None,
            applies: 0,
            park_real: Default::default(),
            preview_side: None,
            _watch: watch,
        };
        this.show(preview, desktops, cx);
        this
    }

    fn clear_pictures(&mut self, cx: &mut gpui::App) {
        for (_, picture) in self.pictures.drain() {
            picture.remove_asset(cx);
        }
    }

    /// Show a made-up surface, or the real displays.
    pub(crate) fn show(
        &mut self,
        preview: Option<&'static str>,
        desktops: bool,
        cx: &mut Context<Self>,
    ) {
        self.clear_pictures(cx);
        let source = Source::for_open(preview, desktops);
        let switched = source != self.source;
        self.source = source;

        self.fix = preview == Some("displays-fix");
        if switched {
            self.layouts = Layouts::default();
            self.motion = motion::Motion::default();
            self.snapshot = None;
            self.preview_side = None;
            self.show_targets = false;
            self.draft = Draft::new(Vec::new(), None);
            self.selected = None;
            self.grab = None;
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
        if self
            .snapshot
            .as_ref()
            .is_some_and(|old| !same_screens(&old.inventory, &snapshot.inventory))
        {
            self.grab = None;
            self.motion = motion::Motion::default();
            self.selected = None;
            self.show_targets = false;
            self.applied = None;
            self.draft = Draft::new(tiles, main);
        } else if self.grab.is_none() {
            self.draft.update_live(tiles, main);
        }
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
        if self.source.example().is_some() {
            return;
        }
        self.generation += 1;
        let generation = self.generation;
        let desktops = self.source == Source::Desktop;
        let names = crate::mac::native::screen_names();
        cx.spawn(async move |this, cx| {
            let (snapshot, snapshot_change, layouts) = cx
                .background_executor()
                .spawn(async move {
                    let change = crate::mac::cg::display_change_state();
                    let snapshot = crate::mac::uc::snapshot(&names);
                    let stable =
                        !change.reconfiguring && crate::mac::cg::display_change_state() == change;
                    (
                        snapshot,
                        stable.then_some(change),
                        crate::state::store().get().unwrap_or_default(),
                    )
                })
                .await;
            let capture = this.update(cx, |d, cx| {
                if d.generation != generation {
                    return None;
                }
                let capture = desktops
                    .then(|| snapshot_change.map(|change| (snapshot.inventory.clone(), change)))
                    .flatten();
                d.layouts = layouts;
                d.clear_pictures(cx);
                // A repaired link shows its confirmation, not the card.
                if !snapshot.diagnoses.iter().any(Diagnosis::needs_fix) {
                    d.fix = false;
                }
                // Auto follows what this read found at once.
                let recommended = crate::park_side::recommended_in(&snapshot.diagnoses);
                tell(&d.shell, cx, move |shell, cx| {
                    shell.uc_read(recommended, cx);
                });
                d.take(snapshot);
                d.reads += 1;
                cx.notify();
                capture
            });
            let Ok(Some((inventory, snapshot_change))) = capture else {
                return;
            };
            let previews = cx
                .background_executor()
                .spawn(async move { crate::mac::screenshot::desktop_previews(&inventory) })
                .await;
            this.update(cx, |d, cx| {
                let publish = PreviewPublish {
                    source: d.source,
                    generation: d.generation,
                    request: generation,
                    snapshot: snapshot_change,
                    captured: previews.change,
                    current: crate::mac::cg::display_change_state(),
                    locked: crate::mac::cg::screen_locked(),
                };
                if publish.allowed() && !previews.pictures.is_empty() {
                    for (id, bytes) in previews.pictures {
                        d.pictures.insert(
                            id,
                            Arc::new(gpui::Image::from_bytes(gpui::ImageFormat::JPEG, bytes)),
                        );
                    }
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
        if self.source.example().is_some() {
            let recommended = self
                .snapshot
                .as_ref()
                .and_then(|s| uc::recommended_side(&s.diagnoses));
            let mut setting = ParkSetting {
                side: recommended.unwrap_or_default(),
                ..ParkSetting::default()
            };
            if let Some(side) = self.preview_side {
                setting = setting.chosen(
                    agent_screen_model::arrangement::ParkChoice::Side(side),
                    recommended,
                );
            }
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

fn same_screens(before: &Inventory, after: &Inventory) -> bool {
    let visible = |s: &&agent_screen_model::inventory::Online| !s.class.hidden();
    before.displays.iter().filter(visible).count() == after.displays.iter().filter(visible).count()
        && before.displays.iter().filter(visible).all(|a| {
            after.get(a.id).is_some_and(|b| {
                a.uuid == b.uuid
                    && a.active == b.active
                    && a.class == b.class
                    && a.mirror_of == b.mirror_of
                    && (a.bounds.width, a.bounds.height) == (b.bounds.width, b.bounds.height)
            })
        })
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
        if !self.fix && self.snapshot.is_some() {
            let fit = self.fit();
            if self.motion.advance(
                &self.draft,
                fit,
                std::time::Instant::now(),
                objc2_app_kit::NSWorkspace::sharedWorkspace()
                    .accessibilityDisplayShouldReduceMotion(),
            ) {
                window.request_animation_frame();
            }
        }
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
            .child(
                div()
                    .absolute()
                    .top(px(9.))
                    .left_0()
                    .w_full()
                    .flex()
                    .justify_center()
                    .text_size(px(13.))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(t("Arrange Displays", "排列显示器")),
            )
            .when(dragging, |d| d.cursor(CursorStyle::ClosedHand))
            .on_mouse_move(cx.listener(|this, e: &gpui::MouseMoveEvent, _, cx| {
                let at = (f32::from(e.position.x), f32::from(e.position.y));
                this.pointer_moved(at, e.pressed_button == Some(MouseButton::Left), cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, e: &gpui::MouseUpEvent, _, cx| {
                    this.mouse_up(Some((f32::from(e.position.x), f32::from(e.position.y))), cx);
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.mouse_up(None, cx)),
            )
            .child(body)
    }
}
