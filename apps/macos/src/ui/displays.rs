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

use super::help_card::{Tone, button};
use super::setup::{park_detail, park_segments};
use super::shell::{Shell, tell};
use super::theme::{self, Theme};
use crate::i18n::t;
use crate::mac::display::ArrangeError;
use crate::mac::uc::Snapshot;
use agent_screen_model::arrangement::{ParkChoice, ParkSetting, Side};
use agent_screen_model::display_drag::{Draft, Tile};
use agent_screen_model::inventory::{Class, Inventory, Online};
use agent_screen_model::model::{DisplayId, Rect};
use agent_screen_model::uc::{self, Diagnosis, End, Link};
use gpui::prelude::FluentBuilder;
use gpui::{
    AnyElement, Bounds, Context, CursorStyle, InteractiveElement, IntoElement, MouseButton,
    ParentElement, Pixels, Render, Role, SharedString, StatefulInteractiveElement, Styled, Task,
    WeakEntity, Window, canvas, div, px, svg,
};
use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

pub const WIDTH: f32 = 640.;
pub const HEIGHT: f32 = 548.;
const CANVAS: (f32, f32) = (592., 236.);
const MAP: (f32, f32) = (520., 200.);
/// After a display change, wait this long for the burst to settle, then
/// read once more later: change callbacks have lagged by 4 s.
const SETTLE: Duration = Duration::from_millis(300);
const LATE: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(250);
/// A press that moves less than this, in window points, is a click.
const CLICK_SLOP: f32 = 3.;
/// How far down from a main tile's top a press takes its menu bar.
const STRIP_GRAB: f32 = 14.;

/// The made-up surfaces `debugShow` opens.
pub const PREVIEWS: [&str; 8] = [
    "displays-ok",
    "displays-multi",
    "displays-closet-link",
    "displays-agent-link",
    "displays-offline-link",
    "displays-edge-held",
    "displays-mirror",
    "displays-fix",
];

/// What a press on the canvas holds.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Grip {
    /// A screen, dragged to a new spot.
    Tile(DisplayId),
    /// The main screen's menu bar, dragged to another screen; `at` is the
    /// pointer in canvas points.
    MenuBar { at: (f32, f32) },
}

#[derive(Clone, Copy, Debug)]
struct Grab {
    grip: Grip,
    /// The press, in window points.
    start: (f32, f32),
    moved: bool,
    /// Held by a script (`debug_arrange`): the real pointer leaves it be.
    scripted: bool,
}

/// How the last Apply went.
#[derive(Clone, Debug, PartialEq)]
enum Applied {
    Done,
    Failed(String),
}

pub struct Displays {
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
    pub fn new(
        shell: WeakEntity<Shell>,
        preview: Option<&'static str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe_window_activation(window, |this: &mut Displays, window, cx| {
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
                if this.update(cx, |d, cx| d.refresh(cx)).is_err() {
                    return;
                }
                cx.background_executor().timer(LATE).await;
                if this.update(cx, |d, cx| d.refresh(cx)).is_err() {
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
    pub fn show(&mut self, preview: Option<&'static str>, cx: &mut Context<Self>) {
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
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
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
            let _ = this.update(cx, |d, cx| {
                if d.generation == generation {
                    // A repaired link shows its confirmation, not the card.
                    if !snapshot.diagnoses.iter().any(|x| x.needs_fix()) {
                        d.fix = false;
                    }
                    // Auto follows what this read found at once.
                    let recommended = crate::park_side::recommended_in(&snapshot.diagnoses);
                    tell(&d.shell, cx, move |shell, cx| {
                        shell.uc_read(recommended, cx)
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
            });
        })
        .detach();
    }

    fn set_fix(&mut self, fix: bool, cx: &mut Context<Self>) {
        self.fix = fix;
        cx.notify();
    }

    /// The shell's side setting and Universal Control's side changed.
    pub fn set_park(&mut self, park: (ParkSetting, Option<Side>), cx: &mut Context<Self>) {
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

    // The arrangement editor.

    /// Whether the user can drag screens now.
    fn arranging(&self) -> bool {
        self.draft.arrangeable() && !self.applying && !self.fix
    }

    /// Begin a drag of `grip` at window point `at`.
    fn press(&mut self, grip: Grip, at: (f32, f32), cx: &mut Context<Self>) {
        if !self.arranging() {
            return;
        }
        if let Grip::Tile(id) = grip {
            self.selected = Some(id);
            if !self.draft.begin(id) {
                return;
            }
        }
        self.held_fit = Some(self.fit());
        self.grab = Some(Grab {
            grip,
            start: at,
            moved: false,
            scripted: false,
        });
        cx.notify();
    }

    /// The pointer moved to window point `at` with the button `down`.
    fn pointer_moved(&mut self, at: (f32, f32), down: bool, cx: &mut Context<Self>) {
        let Some(mut grab) = self.grab.filter(|g| !g.scripted) else {
            return;
        };
        if !down {
            // The button came up where no mouse-up reached the window.
            self.release(cx);
            return;
        }
        let (dx, dy) = (at.0 - grab.start.0, at.1 - grab.start.1);
        if !grab.moved && dx.abs() < CLICK_SLOP && dy.abs() < CLICK_SLOP {
            return;
        }
        grab.moved = true;
        let Some(fit) = self.held_fit else {
            return;
        };
        match grab.grip {
            Grip::Tile(_) => {
                if let Some(drag) = self.draft.drag() {
                    let to = (
                        drag.from.x + dx as f64 / fit.scale,
                        drag.from.y + dy as f64 / fit.scale,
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

    /// The button came up: the screen stays where it snapped, or the menu
    /// bar goes to the screen under the pointer.
    fn release(&mut self, cx: &mut Context<Self>) {
        let Some(grab) = self.grab.take() else {
            return;
        };
        match grab.grip {
            Grip::Tile(_) => self.draft.end(),
            Grip::MenuBar { at } if grab.moved => {
                if let Some(fit) = self.held_fit {
                    let point = fit.unplace(at);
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
            }
            Grip::MenuBar { .. } => {}
        }
        self.held_fit = None;
        // Apply any snapshot that arrived while the drag held the draft.
        if let Some(snapshot) = self.snapshot.take() {
            self.take(snapshot);
        }
        cx.notify();
    }

    fn set_main(&mut self, id: DisplayId, cx: &mut Context<Self>) -> bool {
        let changed = self.draft.set_main(id);
        if changed {
            self.applied = None;
            cx.notify();
        }
        changed
    }

    fn reset(&mut self, cx: &mut Context<Self>) {
        self.draft.reset();
        self.grab = None;
        self.held_fit = None;
        self.applied = None;
        if let Some(snapshot) = self.snapshot.take() {
            self.take(snapshot);
        }
        cx.notify();
    }

    /// Apply the draft: one display configuration, run by Core off the
    /// main thread. A preview takes it into its made-up displays, or fails
    /// as macOS would with `fail`.
    fn apply(&mut self, fail: bool, cx: &mut Context<Self>) {
        if self.applying || !self.draft.changed() || self.grab.is_some() {
            return;
        }
        let plan = self.draft.applied();
        if self.preview.is_some() {
            let result = if fail {
                Err(ArrangeError::Refused(1001))
            } else {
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
            let _ = this.update(cx, |d, cx| {
                d.applying = false;
                d.finish(result, cx);
                d.refresh(cx);
            });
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
    pub fn debug_arrange(
        &mut self,
        action: &str,
        id: Option<DisplayId>,
        to: Option<(f64, f64)>,
        fail: bool,
        hold: bool,
        cx: &mut Context<Self>,
    ) -> Result<serde_json::Value, String> {
        match action {
            "drag" => {
                let id = id.ok_or("id is required")?;
                let to = to.ok_or("x and y are required")?;
                if !self.arranging() || self.grab.is_some() {
                    return Err("this arrangement can't be dragged".into());
                }
                self.selected = Some(id);
                if !self.draft.begin(id) {
                    return Err(format!("no display {id} to drag"));
                }
                let rect = self.draft.drag_to(to);
                self.applied = None;
                if hold {
                    // Held as under the pointer: the drag shows until drop.
                    self.held_fit = Some(self.fit());
                    self.grab = Some(Grab {
                        grip: Grip::Tile(id),
                        start: (0., 0.),
                        moved: true,
                        scripted: true,
                    });
                } else {
                    self.draft.end();
                }
                cx.notify();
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
                if self.preview.is_none() {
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

    /// What the window shows and holds, for `debugDisplaysState`.
    pub fn debug_state(&self) -> serde_json::Value {
        let mut state = match &self.snapshot {
            Some(s) => snapshot_json(s),
            None => serde_json::json!({}),
        };
        let park = self.park();
        let rect = |r: &Rect| serde_json::json!([r.x, r.y, r.width, r.height]);
        state["window"] = serde_json::json!({
            "open": true,
            "preview": self.preview,
            "fix": self.fix,
            "reads": self.reads,
            "lines": self.lines(park),
            "buttons": self.buttons(park).iter().map(|(id, _)| *id).collect::<Vec<_>>(),
            "arrangeButtons": self.arrange_buttons().iter().map(|(id, _)| *id).collect::<Vec<_>>(),
            "arrange": {
                "arrangeable": self.draft.arrangeable(),
                "tiles": self.draft.tiles().iter().map(|t| serde_json::json!({
                    "id": t.id,
                    "bounds": rect(&t.rect),
                    "main": t.id == self.draft.main(),
                })).collect::<Vec<_>>(),
                "main": self.draft.main(),
                "selected": self.selected,
                "changed": self.draft.changed(),
                "moves": self.draft.moves().iter().map(|(id, (x, y))| serde_json::json!([id, x, y])).collect::<Vec<_>>(),
                "valid": agent_screen_model::display_drag::valid(&self.draft.applied()),
                "applying": self.applying,
                "applies": self.applies,
                "applied": match &self.applied {
                    None => serde_json::Value::Null,
                    Some(Applied::Done) => "done".into(),
                    Some(Applied::Failed(_)) => "failed".into(),
                },
            },
            "park": {
                "mode": park.0.mode.as_str(),
                "side": park.0.side.as_str(),
                "recommended": park.1.map(|s| s.as_str()),
                "offer": self.park_offer(park).map(|s| s.as_str()),
            },
        });
        state
    }

    /// The line under the map: what the editor does now.
    fn arrange_line(&self) -> Option<(String, LineLook)> {
        let s = self.snapshot.as_ref()?;
        let count = s.inventory.ui_tiles().len();
        Some(match &self.applied {
            _ if self.applying => (t("Applying…", "正在应用…").into(), LineLook::Plain),
            Some(Applied::Failed(text)) => (text.clone(), LineLook::Warn),
            Some(Applied::Done) if !self.draft.changed() => (
                t("Arrangement applied.", "排列已应用。").into(),
                LineLook::Ok,
            ),
            _ if count <= 1 => (
                t("1 display connected", "已连接 1 块显示器").into(),
                LineLook::Plain,
            ),
            _ if self.draft.changed() => (
                t(
                    "Not applied yet. Your screens move when you apply.",
                    "尚未应用，点“应用排列”后屏幕才会移动。",
                )
                .into(),
                LineLook::Plain,
            ),
            _ => (
                t(
                    "Drag a display to arrange. Drag the menu bar to pick the main display.",
                    "拖动显示器来排列，拖动菜单栏可设为主显示器。",
                )
                .into(),
                LineLook::Plain,
            ),
        })
    }

    /// Every line of text the window shows now, in the UI language.
    fn lines(&self, park: (ParkSetting, Option<Side>)) -> Vec<String> {
        let Some(s) = &self.snapshot else {
            return vec![t("Reading displays…", "正在读取显示器…").to_string()];
        };
        let mut lines: Vec<String> = s
            .inventory
            .ui_tiles()
            .iter()
            .map(|tile| tile_name(&s.inventory, tile.display.id()))
            .collect();
        if self.fix {
            lines.push(
                t(
                    "Link the Other Mac to Your Screen",
                    "把另一台 Mac 链接到你的屏幕",
                )
                .into(),
            );
            lines.extend(fix_sentence(s));
            lines.push(fix_note().into());
            return lines;
        }
        lines.extend(self.arrange_line().map(|(text, _)| text));
        lines.extend(hidden_line(&s.inventory));
        lines.push(t("Agent Displays", "Agent 显示器").into());
        lines.push(park_detail(park.0, park.1).0);
        lines.push(t("Universal Control", "通用控制").into());
        lines.extend(s.diagnoses.iter().filter_map(|d| line(d, &s.inventory)));
        lines
    }

    /// The buttons shown now, by id and label.
    fn buttons(&self, park: (ParkSetting, Option<Side>)) -> Vec<(&'static str, String)> {
        let mut out = Vec::new();
        if let Some(s) = &self.snapshot {
            if self.fix {
                out.push(("displays-fix-open", open_label().into()));
                out.push(("displays-fix-done", t("Done", "完成").into()));
                return out;
            }
            if let Some(side) = self.park_offer(park) {
                out.push(("displays-park", park_label(side).into()));
            }
            if s.diagnoses.iter().any(Diagnosis::needs_fix) {
                out.push(("displays-how", t("How to Fix", "修复方法").into()));
            }
        }
        out.push(("displays-open", open_label().into()));
        out
    }

    /// The editor's buttons under the map, by id and label.
    fn arrange_buttons(&self) -> Vec<(&'static str, String)> {
        let mut out = Vec::new();
        if !self.arranging() || self.grab.is_some() {
            return out;
        }
        if let Some(id) = self.selected
            && id != self.draft.main()
        {
            out.push(("displays-main", t("Set as Main", "设为主显示器").into()));
        }
        if self.draft.changed() {
            out.push(("displays-reset", t("Reset", "重置").into()));
            out.push(("displays-apply", t("Apply Arrangement", "应用排列").into()));
        }
        out
    }

    fn fit(&self) -> Fit {
        if let Some(fit) = self.held_fit {
            return fit;
        }
        let rects: Vec<Rect> = self
            .draft
            .tiles()
            .iter()
            .chain(self.draft.live())
            .map(|t| t.rect)
            .collect();
        Fit::new(&rects, CANVAS)
    }

    fn canvas_origin(&self) -> (f32, f32) {
        self.canvas_at
            .get()
            .map(|b| (f32::from(b.origin.x), f32::from(b.origin.y)))
            .unwrap_or_default()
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

#[derive(Clone, Copy, PartialEq)]
enum LineLook {
    Plain,
    Ok,
    Warn,
}

/// The snapshot as JSON: classes, tiles and the diagnosis, in English.
pub fn snapshot_json(s: &Snapshot) -> serde_json::Value {
    let rect = |r: &Rect| serde_json::json!([r.x, r.y, r.width, r.height]);
    let classes: Vec<_> = s
        .inventory
        .displays
        .iter()
        .map(|d| {
            let (vendor, model) = crate::mac::cg::vendor_model(d.id);
            serde_json::json!({
                "id": d.id,
                "class": d.class.as_str(),
                "vendor": vendor,
                "model": model,
                "active": d.active,
                "bounds": rect(&d.bounds),
            })
        })
        .collect();
    let tiles: Vec<_> = s
        .inventory
        .ui_tiles()
        .iter()
        .map(|t| {
            let (vendor, model) = crate::mac::cg::vendor_model(t.display.id());
            serde_json::json!({
                "id": t.display.id(),
                "members": t.names.len(),
                "main": t.main,
                "vendor": vendor,
                "model": model,
                "bounds": rect(&t.bounds),
            })
        })
        .collect();
    let counts: serde_json::Map<String, serde_json::Value> = Class::ALL
        .iter()
        .map(|c| (c.as_str().to_string(), s.inventory.count(*c).into()))
        .collect();
    serde_json::json!({
        "classes": classes,
        "counts": counts,
        "hidden": s.inventory.hidden_count(),
        "tiles": tiles,
        "diagnosis": s.diagnoses.iter().map(|d| d.line(&s.inventory)).collect::<Vec<_>>(),
        "fix": s.diagnoses.iter().any(Diagnosis::needs_fix),
        "recommended": uc::recommended_side(&s.diagnoses).map(|s| s.as_str()),
    })
}

fn open_label() -> &'static str {
    t("Open Displays Settings", "打开显示器设置")
}

fn park_label(side: Side) -> &'static str {
    match side {
        Side::Left => t("Park on the Left", "停到左侧"),
        Side::Right => t("Park on the Right", "停到右侧"),
    }
}

fn fix_note() -> &'static str {
    t(
        "Come back here after the drag. This window checks the link again.",
        "拖完回到这里，窗口会再次检查链接。",
    )
}

/// The name a user display goes by: macOS's name, or a plain one.
fn tile_name(inventory: &Inventory, id: DisplayId) -> String {
    let Some(d) = inventory.get(id) else {
        return t("a display", "一块显示器").into();
    };
    let mut names = vec![name(d)];
    names.extend(
        inventory
            .displays
            .iter()
            .filter(|m| m.class == Class::MirrorSecondary && m.mirror_of == Some(id))
            .map(name),
    );
    names.join(" + ")
}

fn name(d: &Online) -> String {
    if !d.name.is_empty() {
        d.name.clone()
    } else if d.builtin {
        t("Built-in Display", "内建显示器").into()
    } else {
        t("Display", "显示器").into()
    }
}

/// What a hidden display is called in a sentence.
fn hidden_name(class: Class) -> &'static str {
    match class {
        Class::Closet => t("AeroSpace's hidden display", "AeroSpace 的隐藏屏"),
        _ => t("an Agent Display", "一块 Agent 显示器"),
    }
}

fn side_name(side: Side) -> &'static str {
    match side {
        Side::Left => t("left", "左侧"),
        Side::Right => t("right", "右侧"),
    }
}

/// What the canvas leaves out, or nothing when it leaves nothing out.
fn hidden_line(inventory: &Inventory) -> Option<String> {
    let agents = inventory.agent_count();
    let closet = inventory.count(Class::Closet) > 0;
    match (agents, closet) {
        (0, false) => None,
        (0, true) => Some(
            t(
                "AeroSpace's hidden display is not shown",
                "未显示 AeroSpace 的隐藏屏",
            )
            .into(),
        ),
        (1, false) => Some(t("1 Agent Display is not shown", "未显示 1 个 Agent 显示器").into()),
        (1, true) => Some(
            t(
                "1 Agent Display and AeroSpace's hidden display are not shown",
                "未显示 1 个 Agent 显示器和 AeroSpace 的隐藏屏",
            )
            .into(),
        ),
        (n, false) => Some(tf!(
            "{n} Agent Displays are not shown",
            "未显示 {n} 个 Agent 显示器"
        )),
        (n, true) => Some(tf!(
            "{n} Agent Displays and AeroSpace's hidden display are not shown",
            "未显示 {n} 个 Agent 显示器和 AeroSpace 的隐藏屏"
        )),
    }
}

/// The window's line for a diagnosis; None for what only diagnostics say.
fn line(d: &Diagnosis, inventory: &Inventory) -> Option<String> {
    Some(match d {
        Diagnosis::OnUser { display, side, .. } => {
            let display = tile_name(inventory, *display);
            match side {
                Some(side) => {
                    let side = side_name(*side);
                    tf!(
                        "The other Mac is linked to the {side} edge of {display}.",
                        "另一台 Mac 链接在{display}{side}。"
                    )
                }
                None => tf!(
                    "The other Mac is linked to {display}.",
                    "另一台 Mac 链接在{display}上。"
                ),
            }
        }
        Diagnosis::OnHidden {
            class: Class::Closet,
            ..
        } => t(
            "The other Mac is linked to AeroSpace's hidden display. Your pointer can't reach it from your screen.",
            "另一台 Mac 链接在 AeroSpace 的隐藏屏上，指针无法从你的屏幕到达。",
        )
        .into(),
        Diagnosis::OnHidden { .. } => t(
            "The other Mac is linked to an Agent Display. Your pointer can't reach it from your screen.",
            "另一台 Mac 链接在一块 Agent 显示器上，指针无法从你的屏幕到达。",
        )
        .into(),
        Diagnosis::EndpointOffline { .. } => t(
            "The stored link points to a display that isn't connected.",
            "已存的链接指向一块未连接的显示器。",
        )
        .into(),
        Diagnosis::EdgeHeld { side, class, .. } => {
            let (side, holder) = (side_name(*side), hidden_name(*class));
            tf!(
                "No stored link. A Mac on the {side} would attach to {holder}, not your screen.",
                "没有已存的链接。{side}的 Mac 会接到{holder}，接不到你的屏幕。"
            )
        }
        Diagnosis::NoLink => t("No stored link.", "没有已存的链接。").into(),
        Diagnosis::Unreadable(_) | Diagnosis::Ambiguous => return None,
    })
}

/// How to Fix's one sentence, naming the user display to drag against.
fn fix_sentence(s: &Snapshot) -> Option<String> {
    let (display, _) = s
        .diagnoses
        .iter()
        .find_map(|d| d.fix_target(&s.inventory))?;
    let display = tile_name(&s.inventory, display.id());
    Some(tf!(
        "In System Settings, drag the other Mac's screen against {display}.",
        "在系统设置里，把另一台 Mac 的屏幕拖到{display}旁边。"
    ))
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

impl Displays {
    fn overview(&self, s: &Snapshot, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let park = self.park();
        let canvas = self.map_view(s, theme, cx);
        let arrange_line = self.arrange_line();
        let hidden = hidden_line(&s.inventory);
        let diagnoses: Vec<(bool, bool, String)> = s
            .diagnoses
            .iter()
            .filter_map(|d| {
                let ok = matches!(d, Diagnosis::OnUser { .. });
                line(d, &s.inventory).map(|l| (d.needs_fix(), ok, l))
            })
            .collect();
        let buttons = self.buttons(park);
        let offer = self.park_offer(park);
        let (park_text, park_warn) = park_detail(park.0, park.1);
        let live = self.preview.is_none();
        div()
            .flex_1()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(canvas)
            .child(self.arrange_bar(arrange_line, hidden, theme, cx))
            .child(section(t("Agent Displays", "Agent 显示器"), theme))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(status_icon(
                        if park_warn {
                            ("icons/alert.svg", theme.orange)
                        } else {
                            ("icons/display.svg", theme.secondary)
                        },
                        0.,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(12.5))
                            .line_height(px(18.))
                            .child(park_text),
                    )
                    .child(park_segments(
                        "displays-side",
                        park.0,
                        &self.shell,
                        live,
                        theme,
                    )),
            )
            .child(section(t("Universal Control", "通用控制"), theme))
            .children(diagnoses.into_iter().map(|(fix, ok, text)| {
                let icon = if fix {
                    ("icons/alert.svg", theme.orange)
                } else if ok {
                    ("icons/check.svg", gpui::rgb(0x34c759).into())
                } else {
                    ("icons/display.svg", theme.secondary)
                };
                div()
                    .flex()
                    .gap(px(10.))
                    .items_start()
                    .child(status_icon(icon, 2.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(12.5))
                            .line_height(px(18.))
                            .child(text),
                    )
            }))
            .child(div().flex_1())
            .child(self.button_row(buttons, offer, theme, cx))
    }

    /// The map of the user's screens. With two or more, each can be
    /// dragged; the main one's menu bar too.
    fn map_view(&self, s: &Snapshot, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let fit = self.fit();
        let tiles = s.inventory.ui_tiles();
        let linked: Vec<(DisplayId, Option<Side>)> = s
            .diagnoses
            .iter()
            .filter_map(|d| match d {
                Diagnosis::OnUser { display, side, .. } => Some((*display, *side)),
                _ => None,
            })
            .collect();
        let arranging = self.arranging();
        let drag = self
            .draft
            .drag()
            .filter(|_| self.grab.is_some_and(|g| g.moved));
        let main = self.draft.main();
        let at = self.canvas_at.clone();
        let mut children: Vec<AnyElement> = Vec::new();
        // Where the dragged screen was when the drag began.
        if let Some(drag) = drag {
            let (x, y, w, h) = fit.place(&drag.from);
            children.push(
                div()
                    .absolute()
                    .left(px(x))
                    .top(px(y))
                    .w(px(w))
                    .h(px(h))
                    .rounded(px(6.))
                    .border_1()
                    .border_dashed()
                    .border_color(theme.secondary.opacity(0.6))
                    .into_any_element(),
            );
        }
        // The dragged screen draws last, over the others.
        let mut order: Vec<&agent_screen_model::inventory::Tile> = tiles.iter().collect();
        order.sort_by_key(|t| drag.is_some_and(|d| d.id == t.display.id()));
        for tile in order {
            let id = tile.display.id();
            let rect = self.draft.rect(id).unwrap_or(tile.bounds);
            let edge = linked.iter().find(|(d, _)| *d == id).map(|(_, s)| *s);
            let movable = arranging && tile.active && self.draft.rect(id).is_some();
            let look = TileLook::User {
                linked: edge.is_some(),
                selected: movable && self.selected == Some(id),
                dragging: drag.is_some_and(|d| d.id == id),
            };
            let menu_bar_away = matches!(self.grab.map(|g| g.grip), Some(Grip::MenuBar { .. }))
                && self.grab.is_some_and(|g| g.moved);
            let view = tile_view(
                fit.place(&rect),
                tile_name(&s.inventory, id),
                Some(size_text(&rect)),
                id == main && !(menu_bar_away && id == main),
                look,
                edge.flatten(),
                theme,
            );
            let view = div()
                .id(gpui::ElementId::Name(format!("displays-tile-{id}").into()))
                .child(view);
            let view = if movable {
                let (_, ty, _, _) = fit.place(&rect);
                view.cursor(CursorStyle::OpenHand).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, e: &gpui::MouseDownEvent, _, cx| {
                        let at = (f32::from(e.position.x), f32::from(e.position.y));
                        let origin = this.canvas_origin();
                        // A press on the main screen's menu bar takes it.
                        let grip = if id == this.draft.main() && at.1 - origin.1 - ty < STRIP_GRAB {
                            Grip::MenuBar {
                                at: (at.0 - origin.0, at.1 - origin.1),
                            }
                        } else {
                            Grip::Tile(id)
                        };
                        this.press(grip, at, cx);
                        cx.stop_propagation();
                    }),
                )
            } else {
                view
            };
            children.push(view.into_any_element());
        }
        // The menu bar on its way to another screen.
        if let Some(Grab {
            grip: Grip::MenuBar { at: (x, y) },
            moved: true,
            ..
        }) = self.grab
        {
            let w = self
                .draft
                .rect(main)
                .map(|r| (r.width * fit.scale) as f32)
                .unwrap_or(80.)
                .clamp(40., 160.);
            children.push(
                div()
                    .absolute()
                    .left(px(x - w / 2.))
                    .top(px(y - 4.))
                    .w(px(w))
                    .h(px(8.))
                    .rounded(px(3.))
                    .bg(theme.secondary.opacity(0.85))
                    .shadow(vec![gpui::BoxShadow {
                        color: gpui::black().opacity(0.25),
                        offset: gpui::point(px(0.), px(2.)),
                        blur_radius: px(6.),
                        spread_radius: px(0.),
                        inset: false,
                    }])
                    .into_any_element(),
            );
        }
        div()
            .id("displays-canvas")
            .relative()
            .flex_none()
            .w(px(CANVAS.0))
            .h(px(CANVAS.1))
            .rounded(px(12.))
            .overflow_hidden()
            .bg(theme.control.opacity(0.5))
            .child(
                canvas(move |bounds, _, _| at.set(Some(bounds)), |_, _, _, _| {})
                    .absolute()
                    .size_full(),
            )
            .children(children)
    }

    /// The editor's line and buttons under the map, and what the map
    /// leaves out.
    fn arrange_bar(
        &self,
        line: Option<(String, LineLook)>,
        hidden: Option<String>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let buttons = self.arrange_buttons();
        let text = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(2.))
            .when_some(line, |d, (text, look)| {
                let (icon, color, label) = match look {
                    LineLook::Plain => (None, theme.secondary, theme.secondary),
                    LineLook::Ok => (
                        Some("icons/check.svg"),
                        gpui::rgb(0x34c759).into(),
                        theme.label,
                    ),
                    LineLook::Warn => (Some("icons/alert.svg"), theme.orange, theme.label),
                };
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .when_some(icon, |d, icon| {
                            d.child(svg().path(icon).flex_none().size(px(13.)).text_color(color))
                        })
                        .child(
                            div()
                                .min_w_0()
                                .text_size(px(11.5))
                                .line_height(px(16.))
                                .text_color(label)
                                .child(text),
                        ),
                )
            })
            .when_some(hidden, |d, hidden| {
                d.child(
                    div()
                        .text_size(px(11.))
                        .line_height(px(15.))
                        .text_color(theme.secondary.opacity(0.8))
                        .child(hidden),
                )
            });
        div()
            .flex_none()
            .min_h(px(30.))
            .flex()
            .items_center()
            .gap(px(8.))
            .child(text)
            .children(buttons.into_iter().map(|(id, label)| {
                let tone = if id == "displays-apply" {
                    Tone::Accent
                } else {
                    Tone::Plain
                };
                let entity = cx.entity().downgrade();
                button(id, label, tone, theme)
                    .px(px(14.))
                    .on_click(move |_, _, cx| {
                        let _ = entity.update(cx, |d, cx| match id {
                            "displays-apply" => d.apply(false, cx),
                            "displays-reset" => d.reset(cx),
                            "displays-main" => {
                                if let Some(selected) = d.selected {
                                    d.set_main(selected, cx);
                                }
                            }
                            _ => {}
                        });
                    })
            }))
    }

    fn button_row(
        &self,
        buttons: Vec<(&'static str, String)>,
        park: Option<Side>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let preview = self.preview.is_some();
        div()
            .flex_none()
            .flex()
            .justify_end()
            .gap(px(8.))
            .children(buttons.into_iter().map(|(id, label)| {
                let tone = match id {
                    "displays-how" | "displays-fix-open" => Tone::Accent,
                    _ => Tone::Plain,
                };
                let shell = self.shell.clone();
                let entity = cx.entity().downgrade();
                button(id, label, tone, theme)
                    .px(px(16.))
                    .on_click(move |_, _, cx| match id {
                        "displays-open" | "displays-fix-open" => open_settings(),
                        "displays-how" => {
                            let _ = entity.update(cx, |d, cx| d.set_fix(true, cx));
                        }
                        "displays-fix-done" => {
                            let _ = entity.update(cx, |d, cx| d.set_fix(false, cx));
                        }
                        // As a click on the side selector (#351). A preview's
                        // made-up data moves nothing.
                        "displays-park" if !preview => {
                            if let Some(side) = park {
                                tell(&shell, cx, move |shell, cx| {
                                    shell.choose_park(ParkChoice::Side(side), cx);
                                });
                            }
                        }
                        _ => {}
                    })
            }))
    }

    fn fix_card(&self, s: &Snapshot, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let target = s.diagnoses.iter().find_map(|d| d.fix_target(&s.inventory));
        let set = s.inventory.uc_set();
        let rects: Vec<Rect> = set.iter().map(|d| d.bounds).collect();
        let fit = Fit::new(&rects, MAP);
        let map = div()
            .id("displays-map")
            .relative()
            .flex_none()
            .w(px(MAP.0))
            .h(px(MAP.1))
            .children(set.iter().map(|d| {
                let target_here = target.is_some_and(|(t, _)| t.id() == d.id);
                let look = if d.class.hidden() {
                    TileLook::Hidden
                } else {
                    TileLook::User {
                        linked: target_here,
                        selected: false,
                        dragging: false,
                    }
                };
                let label = if d.class.hidden() {
                    String::new()
                } else {
                    tile_name(&s.inventory, d.id)
                };
                tile_view(
                    fit.place(&d.bounds),
                    label,
                    None,
                    d.main,
                    look,
                    target.filter(|_| target_here).and_then(|(_, side)| side),
                    theme,
                )
            }));
        let sentence = fix_sentence(s);
        let park = self.park();
        div()
            .id("displays-fix")
            .role(Role::Dialog)
            .flex_1()
            .flex()
            .flex_col()
            .gap(px(10.))
            .p(px(16.))
            .rounded(px(18.))
            .bg(theme.control.opacity(0.5))
            .border_1()
            .border_color(theme.card_border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .child(
                        svg()
                            .path("icons/display.svg")
                            .size(px(15.))
                            .text_color(theme.accent),
                    )
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(t(
                                "Link the Other Mac to Your Screen",
                                "把另一台 Mac 链接到你的屏幕",
                            )),
                    ),
            )
            .child(div().flex().justify_center().child(map))
            .children(
                sentence.map(|text| div().text_size(px(12.5)).line_height(px(18.)).child(text)),
            )
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(theme.secondary)
                    .child(fix_note()),
            )
            .child(div().flex_1())
            .child(self.button_row(self.buttons(park), None, theme, cx))
    }
}

/// A small heading over a part of the window.
fn section(title: &'static str, theme: &Theme) -> impl IntoElement {
    div()
        .mt(px(4.))
        .text_size(px(11.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(theme.secondary)
        .child(title)
}

fn status_icon((path, color): (&'static str, gpui::Hsla), top: f32) -> impl IntoElement {
    svg()
        .path(path)
        .flex_none()
        .mt(px(top))
        .size(px(14.))
        .text_color(color)
}

fn size_text(r: &Rect) -> String {
    format!("{} × {}", r.width.round() as i64, r.height.round() as i64)
}

#[derive(Clone, Copy)]
enum TileLook {
    User {
        linked: bool,
        selected: bool,
        dragging: bool,
    },
    Hidden,
}

/// One display on the canvas or the map. `edge` marks the side the other
/// Mac meets.
fn tile_view(
    at: (f32, f32, f32, f32),
    label: String,
    size: Option<String>,
    main: bool,
    look: TileLook,
    edge: Option<Side>,
    theme: &Theme,
) -> impl IntoElement {
    let (x, y, w, h) = at;
    let (bg, border, width) = match look {
        TileLook::User { dragging: true, .. } => (theme.accent.opacity(0.22), theme.accent, 2.),
        TileLook::User { selected: true, .. } => (theme.accent.opacity(0.1), theme.accent, 2.),
        TileLook::User { linked: true, .. } => (theme.accent.opacity(0.14), theme.accent, 2.),
        TileLook::User { .. } => (theme.card, theme.card_border, 1.),
        TileLook::Hidden => (gpui::transparent_black(), theme.secondary.opacity(0.45), 1.),
    };
    let user = matches!(look, TileLook::User { .. });
    let lifted = matches!(look, TileLook::User { dragging: true, .. });
    div()
        .absolute()
        .left(px(x))
        .top(px(y))
        .w(px(w))
        .h(px(h))
        .rounded(px(6.))
        .bg(bg)
        .border(px(width))
        .border_color(border)
        .overflow_hidden()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .when(lifted, |d| {
            d.shadow(vec![gpui::BoxShadow {
                color: gpui::black().opacity(0.22),
                offset: gpui::point(px(0.), px(4.)),
                blur_radius: px(12.),
                spread_radius: px(0.),
                inset: false,
            }])
        })
        .when(main && user, |d| {
            d.child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .h(px((h * 0.06).clamp(3., 8.)))
                    // Seen on a plain tile and on a tinted, selected one.
                    .bg(theme.secondary.opacity(0.55)),
            )
        })
        .when_some(edge, |d, side| {
            let bar = div()
                .absolute()
                .top(px(h * 0.2))
                .h(px(h * 0.6))
                .w(px(4.))
                .rounded_full()
                .bg(theme.accent);
            d.child(match side {
                Side::Left => bar.left(px(2.)),
                Side::Right => bar.right(px(2.)),
            })
        })
        .when(!label.is_empty(), |d| {
            d.child(
                div()
                    .max_w(px((w - 12.).max(0.)))
                    .truncate()
                    .text_size(px(11.5))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(label),
            )
        })
        .when_some(size, |d, size| {
            d.child(
                div()
                    .text_size(px(10.5))
                    .text_color(theme.secondary)
                    .child(size),
            )
        })
}

/// Global display rects scaled to fit a box, centered, with a margin.
#[derive(Clone, Copy, Debug)]
struct Fit {
    origin: (f64, f64),
    scale: f64,
    offset: (f64, f64),
}

impl Fit {
    fn new(rects: &[Rect], (w, h): (f32, f32)) -> Fit {
        let margin = 16.;
        let Some(first) = rects.first() else {
            return Fit {
                origin: (0., 0.),
                scale: 1.,
                offset: (0., 0.),
            };
        };
        let all = rects.iter().fold(*first, |a, r| a.union(r));
        let (bw, bh) = (w as f64 - margin * 2., h as f64 - margin * 2.);
        let scale = (bw / all.width.max(1.)).min(bh / all.height.max(1.));
        Fit {
            origin: (all.x, all.y),
            scale,
            offset: (
                margin + (bw - all.width * scale) / 2.,
                margin + (bh - all.height * scale) / 2.,
            ),
        }
    }

    fn place(&self, r: &Rect) -> (f32, f32, f32, f32) {
        let gap = 1.5;
        (
            ((r.x - self.origin.0) * self.scale + self.offset.0 + gap) as f32,
            ((r.y - self.origin.1) * self.scale + self.offset.1 + gap) as f32,
            (r.width * self.scale - gap * 2.).max(4.) as f32,
            (r.height * self.scale - gap * 2.).max(4.) as f32,
        )
    }

    /// The global point at canvas point `at`.
    fn unplace(&self, (x, y): (f32, f32)) -> (f64, f64) {
        (
            (x as f64 - self.offset.0) / self.scale + self.origin.0,
            (y as f64 - self.offset.1) / self.scale + self.origin.1,
        )
    }
}

/// Open System Settings > Displays on the user's screen. Only a click
/// does; no script presses it.
pub fn open_settings() {
    let _ = std::process::Command::new("/usr/bin/open")
        .arg("x-apple.systempreferences:com.apple.Displays-Settings.extension")
        .spawn();
}

/// The made-up data each preview surface shows, through the same
/// inventory and diagnosis the real read uses. Synthetic UUIDs.
fn made_up(surface: &str) -> Option<Snapshot> {
    fn online(id: DisplayId, class: Class, bounds: Rect, name: &str) -> Online {
        Online {
            id,
            uuid: format!("00000000-0000-0000-0000-{id:012X}"),
            name: name.into(),
            bounds,
            active: true,
            main: false,
            builtin: false,
            mirror_of: None,
            class,
        }
    }
    let uuid = |id: DisplayId| format!("00000000-0000-0000-0000-{id:012X}");
    let peer = "11111111-2222-3333-4444-555555555555".to_string();
    let end = |device: &str, display: String| End {
        device: device.into(),
        display,
    };
    let mut builtin = online(
        1,
        Class::User,
        Rect::new(0., 0., 1728., 1117.),
        t("Built-in Retina Display", "内建视网膜显示器"),
    );
    builtin.main = true;
    builtin.builtin = true;
    let mut displays = vec![builtin];
    let agents = |displays: &mut Vec<Online>, count: u32, x: f64| {
        for i in 0..count {
            displays.push(online(
                10 + i,
                Class::Ours,
                Rect::new(x + 1280. * i as f64, -800., 1280., 800.),
                "",
            ));
        }
    };
    let closet = online(30, Class::Closet, Rect::new(1728., 1117., 1920., 1080.), "");
    let links: Vec<Link> = match surface {
        "displays-ok" => {
            displays.push(online(
                2,
                Class::User,
                Rect::new(-2560., -323., 2560., 1440.),
                "Studio Display",
            ));
            agents(&mut displays, 3, 1728.);
            displays.push(closet);
            vec![Link {
                edge: uc::EDGE_FIRST_LEFT,
                first: end("PEER", peer),
                second: end("HERE", uuid(1)),
            }]
        }
        "displays-multi" => {
            // Three screens to arrange, the other Mac linked on the right
            // edge of the rightmost: Auto parks on the left.
            displays.push(online(
                2,
                Class::User,
                Rect::new(-2560., -323., 2560., 1440.),
                "Studio Display",
            ));
            displays.push(online(
                3,
                Class::User,
                Rect::new(1728., 0., 1920., 1080.),
                "DELL U2720Q",
            ));
            agents(&mut displays, 2, -3840.);
            vec![Link {
                edge: uc::EDGE_FIRST_LEFT,
                first: end("PEER", peer),
                second: end("HERE", uuid(3)),
            }]
        }
        "displays-closet-link" | "displays-fix" => {
            agents(&mut displays, 4, 1728.);
            displays.push(closet);
            // As on the developer's Mac: the peer's built-in display has
            // the same UUID as this one.
            vec![Link {
                edge: uc::EDGE_FIRST_LEFT,
                first: end("PEER", uuid(1)),
                second: end("HERE", uuid(30)),
            }]
        }
        "displays-agent-link" => {
            agents(&mut displays, 3, 1728.);
            displays.push(closet);
            vec![Link {
                edge: uc::EDGE_FIRST_LEFT,
                first: end("PEER", peer),
                second: end("HERE", uuid(12)),
            }]
        }
        "displays-offline-link" => {
            agents(&mut displays, 2, 1728.);
            vec![Link {
                edge: uc::EDGE_FIRST_LEFT,
                first: end("PEER", peer.clone()),
                second: end("HERE", "99999999-8888-7777-6666-555555555555".into()),
            }]
        }
        "displays-edge-held" => {
            agents(&mut displays, 3, 1728.);
            vec![]
        }
        "displays-mirror" => {
            let mut tv = online(
                3,
                Class::MirrorSecondary,
                Rect::new(0., 0., 1728., 1117.),
                "TV",
            );
            tv.mirror_of = Some(1);
            displays.push(tv);
            displays.push(online(
                2,
                Class::User,
                Rect::new(1728., 0., 1920., 1080.),
                "DELL U2720Q",
            ));
            vec![]
        }
        _ => return None,
    };
    let inventory = Inventory::new(displays);
    let diagnoses = uc::diagnose(Ok(links), &inventory);
    Some(Snapshot {
        inventory,
        diagnoses,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_preview_has_made_up_data_and_the_intended_diagnosis() {
        crate::i18n::set_for_test(crate::i18n::Lang::En);
        let first = |s: &str| made_up(s).unwrap().diagnoses[0].clone();
        assert!(matches!(first("displays-ok"), Diagnosis::OnUser { .. }));
        assert!(matches!(
            first("displays-multi"),
            Diagnosis::OnUser {
                display: 3,
                side: Some(Side::Right),
                ..
            }
        ));
        assert_eq!(
            uc::recommended_side(&made_up("displays-multi").unwrap().diagnoses),
            Some(Side::Left)
        );
        assert!(matches!(
            first("displays-closet-link"),
            Diagnosis::OnHidden {
                class: Class::Closet,
                ..
            }
        ));
        assert!(matches!(
            first("displays-agent-link"),
            Diagnosis::OnHidden {
                class: Class::Ours,
                ..
            }
        ));
        assert!(matches!(
            first("displays-offline-link"),
            Diagnosis::EndpointOffline { .. }
        ));
        assert_eq!(first("displays-edge-held").park_instead(), Some(Side::Left));
        assert_eq!(first("displays-mirror"), Diagnosis::NoLink);
        assert_eq!(
            made_up("displays-mirror")
                .unwrap()
                .inventory
                .ui_tiles()
                .len(),
            2
        );
        for surface in PREVIEWS {
            assert!(made_up(surface).is_some(), "{surface}");
        }
        assert!(made_up("displays").is_none());
    }

    #[test]
    fn the_multi_preview_is_a_valid_arrangement_of_three() {
        let s = made_up("displays-multi").unwrap();
        let (tiles, main) = live_tiles(&s.inventory);
        assert_eq!(tiles.len(), 3);
        assert_eq!(main, Some(1));
        assert!(agent_screen_model::display_drag::valid(&tiles));
        let draft = Draft::new(tiles, main);
        assert!(draft.arrangeable());
        assert!(!draft.changed());
    }

    #[test]
    fn the_hidden_line_names_what_it_leaves_out() {
        crate::i18n::set_for_test(crate::i18n::Lang::En);
        let s = made_up("displays-closet-link").unwrap();
        assert_eq!(
            hidden_line(&s.inventory).as_deref(),
            Some("4 Agent Displays and AeroSpace's hidden display are not shown")
        );
        let mirror = made_up("displays-mirror").unwrap();
        assert_eq!(hidden_line(&mirror.inventory), None);
    }

    #[test]
    fn fit_maps_a_canvas_point_back_to_the_global_point() {
        let fit = Fit::new(&[Rect::new(-2560., -323., 6208., 1440.)], CANVAS);
        let (x, y, _, _) = fit.place(&Rect::new(0., 0., 100., 100.));
        let back = fit.unplace((x - 1.5, y - 1.5));
        assert!((back.0).abs() < 0.01 && (back.1).abs() < 0.01, "{back:?}");
    }
}
