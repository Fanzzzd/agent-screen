//! The Displays Window's arrangement editor: dragging screens and the menu
//! bar on the map, Apply, and the scripted drag behind `debugDisplaysArrange`.

use super::map::Fit;
use super::text::tile_name;
use super::{Applied, Displays, live_tiles};
use crate::i18n::t;
use crate::mac::display::ArrangeError;
use crate::mac::uc::Snapshot;
use agent_screen_model::arrangement::Side;
use agent_screen_model::display_drag::{Draft, Layout, Layouts};
use agent_screen_model::inventory::{Class, Inventory};
use agent_screen_model::model::{DisplayId, Rect};
use gpui::Context;

/// A press that moves less than this, in window points, is a click.
const CLICK_SLOP: f32 = 3.;
/// How far down from a main tile's top a press takes its menu bar.
pub(super) const STRIP_GRAB: f32 = 14.;

/// What a press on the canvas holds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Grip {
    Park {
        from: Side,
        at: (f32, f32),
    },
    /// A screen, dragged to a new spot.
    Tile(DisplayId),
    /// The main screen's menu bar, dragged to another screen; `at` is the
    /// pointer in canvas points.
    MenuBar {
        at: (f32, f32),
    },
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Grab {
    pub(super) grip: Grip,
    /// The press, in window points.
    start: (f32, f32),
    fit: Fit,
    pub(super) moved: bool,
    /// Held by a script (`debug_arrange`): the real pointer leaves it be.
    scripted: bool,
}

impl Displays {
    /// Whether the user can drag screens now.
    pub(super) fn arranging(&self) -> bool {
        self.draft.arrangeable() && !self.applying && !self.fix
    }

    /// Begin a drag of `grip` at window point `at`.
    pub(super) fn press(&mut self, grip: Grip, at: (f32, f32), cx: &mut Context<Self>) {
        if self.applying
            || self.fix
            || self.grab.is_some()
            || (!matches!(grip, Grip::Park { .. }) && !self.arranging())
        {
            return;
        }
        let fit = self.fit();
        if let Grip::Tile(id) = grip {
            if !self.draft.begin(id) {
                return;
            }
            self.selected = Some(id);
            self.show_targets = false;
        }
        if !matches!(grip, Grip::Park { .. }) {
            self.motion
                .settle(&self.draft, fit, std::time::Instant::now());
        }
        self.grab = Some(Grab {
            grip,
            start: at,
            fit,
            moved: false,
            scripted: false,
        });
        cx.notify();
    }

    /// The pointer moved to window point `at` with the button `down`.
    pub(super) fn pointer_moved(&mut self, at: (f32, f32), down: bool, cx: &mut Context<Self>) {
        let Some(mut grab) = self.grab.filter(|g| !g.scripted) else {
            return;
        };
        if !down {
            // The button came up where no mouse-up reached the window.
            self.mouse_up(None, cx);
            return;
        }
        let (dx, dy) = (at.0 - grab.start.0, at.1 - grab.start.1);
        if !grab.moved && dx.abs() < CLICK_SLOP && dy.abs() < CLICK_SLOP {
            return;
        }
        grab.moved = true;
        let fit = grab.fit;
        match grab.grip {
            Grip::Park { from, .. } => {
                let origin = self.canvas_origin();
                grab.grip = Grip::Park {
                    from,
                    at: (at.0 - origin.0, at.1 - origin.1),
                };
            }
            Grip::Tile(_) => {
                if let Some(drag) = self.draft.drag() {
                    let to = (
                        drag.from.x + f64::from(dx) / fit.scale,
                        drag.from.y + f64::from(dy) / fit.scale,
                    );
                    self.draft.drag_to(to);
                    self.applied = None;
                }
            }
            Grip::MenuBar { .. } => {
                let origin = self.canvas_origin();
                grab.grip = Grip::MenuBar {
                    at: (at.0 - origin.0, at.1 - origin.1),
                };
            }
        }
        self.grab = Some(grab);
        cx.notify();
    }

    pub(super) fn mouse_up(&mut self, at: Option<(f32, f32)>, cx: &mut Context<Self>) {
        if self.grab.is_some_and(|g| g.scripted) {
            return;
        }
        if let Some(at) = at {
            self.pointer_moved(at, true, cx);
        }
        if let Some(Grab {
            grip: Grip::Park { from, .. },
            moved: true,
            ..
        }) = self.grab
            && let Some((x, y)) = at
        {
            let origin = self.canvas_origin();
            if super::parking::target((x - origin.0, y - origin.1)) == Some(from.other()) {
                self.park_on(from.other(), cx);
            }
        }
        self.release(cx);
    }

    /// The button came up: the screen stays where it snapped, or the menu
    /// bar goes to the screen under the pointer.
    pub(super) fn release(&mut self, cx: &mut Context<Self>) {
        let Some(grab) = self.grab else {
            return;
        };
        match grab.grip {
            Grip::Tile(_) => {
                self.draft.end();
                self.show_targets = !grab.moved;
            }
            Grip::MenuBar { at } if grab.moved => {
                let point = grab.fit.unplace(at);
                let target = self
                    .draft
                    .tiles()
                    .iter()
                    .find(|t| t.rect.contains(point))
                    .map(|t| t.id);
                if let Some(id) = target
                    && self.draft.set_main(id)
                {
                    self.selected = Some(id);
                    self.applied = None;
                }
            }
            Grip::MenuBar { .. } | Grip::Park { .. } => {}
        }
        self.finish_grab(cx);
    }

    pub(super) fn cancel_pointer_drag(&mut self, cx: &mut Context<Self>) {
        if self.grab.is_some_and(|g| !g.scripted) {
            self.draft.cancel();
            self.finish_grab(cx);
        }
    }

    fn finish_grab(&mut self, cx: &mut Context<Self>) {
        self.grab = None;
        self.motion.release();
        // Apply any snapshot that arrived while the drag held the draft.
        if let Some(snapshot) = self.snapshot.take() {
            self.take(snapshot);
        }
        cx.notify();
    }

    pub(super) fn set_main(&mut self, id: DisplayId, cx: &mut Context<Self>) -> bool {
        let changed = self.draft.set_main(id);
        if changed {
            self.applied = None;
            cx.notify();
        }
        changed
    }

    pub(super) fn reset(&mut self, cx: &mut Context<Self>) {
        self.draft.reset();
        self.show_targets = false;
        self.selected = None;
        self.applied = None;
        self.finish_grab(cx);
    }

    pub(super) fn recalled(&self) -> Option<Draft> {
        self.layouts
            .recalled(&self.draft, &self.snapshot.as_ref()?.inventory)
    }

    pub(super) fn recall(&mut self, cx: &mut Context<Self>) {
        if self.arranging()
            && self.grab.is_none()
            && let Some(draft) = self.recalled()
        {
            self.draft = draft;
            self.selected = None;
            self.show_targets = false;
            self.applied = None;
            cx.notify();
        }
    }

    /// Apply the draft: one display configuration, run by Core off the
    /// main thread. A preview takes it into its made-up displays, or fails
    /// as macOS would with `fail`.
    pub(super) fn apply(&mut self, fail: bool, cx: &mut Context<Self>) {
        if self.applying || !self.draft.changed() || self.grab.is_some() {
            return;
        }
        let plan = self.draft.applied();
        let layout = self
            .snapshot
            .as_ref()
            .and_then(|s| Layout::capture(&self.draft, &s.inventory));
        self.show_targets = false;
        if self.source.example().is_some() {
            let result = if fail {
                Err(ArrangeError::Refused(1001))
            } else {
                if let Some(layout) = layout {
                    self.layouts.remember(layout);
                }
                self.apply_made_up();
                Ok(())
            };
            self.finish(result, cx);
            return;
        }
        self.applying = true;
        self.applied = None;
        cx.notify();
        let shell = self.shell.clone();
        cx.spawn(async move |this, cx| {
            let task = shell.update(cx, |shell, cx| shell.arrange(plan, cx));
            let result = match task {
                Ok(task) => task.await,
                Err(_) => Err(ArrangeError::Changed),
            };
            if result.is_ok()
                && let Some(layout) = layout
            {
                cx.background_executor()
                    .spawn(async move {
                        let saved = crate::state::store().update(|mut layouts: Layouts| {
                            layouts.remember(layout);
                            ((), Some(layouts))
                        });
                        if let Err(error) = saved {
                            tracing::warn!("could not save the display arrangement: {error}");
                        }
                    })
                    .await;
            }
            this.update(cx, |d, cx| {
                d.applying = false;
                d.finish(result, cx);
                d.refresh(cx);
            })
            .ok();
        })
        .detach();
    }

    fn finish(&mut self, result: Result<(), ArrangeError>, cx: &mut Context<Self>) {
        self.applies += 1;
        self.applied = Some(match result {
            Ok(()) => Applied::Done,
            Err(error) => Applied::Failed(self.error_text(&error)),
        });
        cx.notify();
    }

    fn error_text(&self, error: &ArrangeError) -> String {
        match error {
            ArrangeError::Refused(code) => tf!(
                "macOS didn't accept the arrangement (error {code}). Nothing moved.",
                "macOS 未接受这个排列（错误 {code}），显示器未移动。"
            ),
            ArrangeError::Changed => t(
                "Your displays changed meanwhile. Check the arrangement and apply again.",
                "显示器在此期间有变化，请检查排列后再应用。",
            )
            .into(),
            ArrangeError::Moved(id) => {
                let name = self
                    .snapshot
                    .as_ref()
                    .map(|s| tile_name(&s.inventory, *id))
                    .unwrap_or_else(|| t("a display", "一块显示器").into());
                tf!(
                    "macOS put {name} somewhere else. The map shows where it is now.",
                    "macOS 把{name}放到了别处，图中是它现在的位置。"
                )
            }
        }
    }

    /// A preview's Apply: its made-up screens take the draft's places.
    fn apply_made_up(&mut self) {
        let Some(snapshot) = &mut self.snapshot else {
            return;
        };
        let applied = self.draft.applied();
        let main = self.draft.main();
        for d in &mut snapshot.inventory.displays {
            if let Some(t) = applied.iter().find(|t| t.id == d.id) {
                d.bounds = t.rect;
            }
            if d.class == Class::User {
                d.main = d.id == main;
            }
        }
        let inventory = Inventory::new(std::mem::take(&mut snapshot.inventory.displays));
        let snapshot = Snapshot {
            diagnoses: snapshot.diagnoses.clone(),
            inventory,
        };
        let (tiles, main) = live_tiles(&snapshot.inventory);
        self.draft = Draft::new(tiles, main);
        self.snapshot = Some(snapshot);
    }

    /// A script's drag, click, Set as Main, Reset or Apply, as the user
    /// would make it (`debugDisplaysArrange`). Positions are global points,
    /// the top-left corner the dragged screen would take before it snaps.
    /// A drag with `hold` stays under way, as with the button still down,
    /// until `drop`.
    /// Apply moves real screens only from a click: a script applies only
    /// a preview's made-up ones.
    pub(crate) fn debug_arrange(
        &mut self,
        action: &str,
        id: Option<DisplayId>,
        to: Option<(f64, f64)>,
        fail: bool,
        hold: bool,
        cx: &mut Context<Self>,
    ) -> Result<serde_json::Value, String> {
        if self
            .grab
            .is_some_and(|g| !g.scripted || !matches!(action, "drag" | "drop" | "reset"))
        {
            return Err("a drag is in progress".into());
        }
        match action {
            "recall" => {
                self.recall(cx);
                Ok(serde_json::json!({}))
            }
            "place" => {
                let point = to.ok_or("x and y are required")?;
                let target = self
                    .targets()
                    .into_iter()
                    .find(|r| r.mid() == point)
                    .ok_or("no placement here")?;
                self.place(target, cx);
                Ok(serde_json::json!({}))
            }
            "park-left" | "park-right" if self.source.example().is_some() => {
                let side = if action == "park-left" {
                    Side::Left
                } else {
                    Side::Right
                };
                self.preview_park_drag(side, cx);
                Ok(serde_json::json!({}))
            }
            "drag" => {
                let id = id.ok_or("id is required")?;
                let to = to.ok_or("x and y are required")?;
                if !self.arranging()
                    || self
                        .grab
                        .is_some_and(|g| !g.scripted || g.grip != Grip::Tile(id))
                {
                    return Err("this arrangement can't be dragged".into());
                }
                if self.grab.is_none() {
                    self.press(Grip::Tile(id), (0., 0.), cx);
                }
                let Some(grab) = &mut self.grab else {
                    return Err(format!("no display {id} to drag"));
                };
                grab.scripted = true;
                grab.moved = true;
                let rect = self.draft.drag_to(to);
                self.applied = None;
                if hold {
                    cx.notify();
                } else {
                    self.release(cx);
                }
                Ok(serde_json::json!({ "snapped": rect.map(|r| [r.x, r.y, r.width, r.height]) }))
            }
            "drop" => {
                self.release(cx);
                Ok(serde_json::json!({}))
            }
            "select" => {
                let id = id.ok_or("id is required")?;
                if self.draft.rect(id).is_none() {
                    return Err(format!("no display {id}"));
                }
                self.selected = Some(id);
                self.show_targets = true;
                cx.notify();
                Ok(serde_json::json!({}))
            }
            "main" => {
                let id = id.ok_or("id is required")?;
                Ok(serde_json::json!({ "changed": self.set_main(id, cx) }))
            }
            "reset" => {
                self.reset(cx);
                Ok(serde_json::json!({}))
            }
            "apply" => {
                if self.source.example().is_none() {
                    return Err(
                        "Apply moves the user's real screens: scripts apply previews only".into(),
                    );
                }
                self.apply(fail, cx);
                Ok(serde_json::json!({}))
            }
            other => Err(format!("unknown action {other}")),
        }
    }
    pub(super) fn targets(&self) -> Vec<Rect> {
        match self.selected {
            Some(id) if self.arranging() && self.grab.is_none() && self.show_targets => {
                self.draft.placements(id)
            }
            _ => Vec::new(),
        }
    }

    pub(super) fn place(&mut self, target: Rect, cx: &mut Context<Self>) {
        if self.arranging()
            && self.grab.is_none()
            && let Some(id) = self.selected
            && self.draft.place(id, target)
        {
            self.show_targets = false;
            self.applied = None;
            cx.notify();
        }
    }

    pub(super) fn fit(&self) -> Fit {
        if let Some(grab) = self.grab {
            return grab.fit;
        }
        let rects: Vec<Rect> = self
            .draft
            .tiles()
            .iter()
            .map(|t| t.rect)
            .chain(self.targets().into_iter().map(|r| {
                let (x, y) = r.mid();
                Rect::new(x, y, 0., 0.)
            }))
            .collect();
        Fit::for_screens(&rects)
    }

    pub(super) fn canvas_origin(&self) -> (f32, f32) {
        self.canvas_at
            .get()
            .map(|b| (f32::from(b.origin.x), f32::from(b.origin.y)))
            .unwrap_or_default()
    }
}
