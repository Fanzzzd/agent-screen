//! Arranging the user's own displays in the Displays window, as System
//! Settings > Displays > Arrange does: a dragged display snaps flush
//! against another one, with no gap and no overlap, aligned edges catch
//! within a magnet distance, and every display stays attached to the
//! others along an edge. Applying puts the main display at 0,0 and
//! moves the rest by the same amount, as macOS keeps the main display
//! at the origin.
//!
//! Only the user's displays take part. Agent Displays and `AeroSpace`'s
//! closet are parked by their own rules (`arrangement::plan`) after the
//! user's displays have moved.

use crate::model::{DisplayId, Rect};
#[cfg(not(test))]
use crate::prelude::*;

mod layouts;
pub use layouts::{Layout, Layouts};

/// How close, in points, an edge must come to an aligned position to
/// catch on it.
pub const MAGNET: f64 = 24.;
/// How long a shared edge must be, in points, for two displays to count
/// as attached. A corner alone attaches nothing in System Settings.
pub const MIN_SHARED: f64 = 40.;
/// Two coordinates this close are the same.
const EPSILON: f64 = 0.5;

/// One of the user's displays as the editor has it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tile {
    pub id: DisplayId,
    pub rect: Rect,
}

/// Whether two rects overlap over a positive area.
pub fn overlaps(a: &Rect, b: &Rect) -> bool {
    a.x < b.max_x() - EPSILON
        && b.x < a.max_x() - EPSILON
        && a.y < b.max_y() - EPSILON
        && b.y < a.max_y() - EPSILON
}

/// The length of the edge `a` and `b` share, 0 when they share none.
pub fn shared_edge(a: &Rect, b: &Rect) -> f64 {
    let span = |a0: f64, a1: f64, b0: f64, b1: f64| (a1.min(b1) - a0.max(b0)).max(0.);
    let near = |p: f64, q: f64| (p - q).abs() <= EPSILON;
    let mut best: f64 = 0.;
    if near(a.max_x(), b.x) || near(b.max_x(), a.x) {
        best = best.max(span(a.y, a.max_y(), b.y, b.max_y()));
    }
    if near(a.max_y(), b.y) || near(b.max_y(), a.y) {
        best = best.max(span(a.x, a.max_x(), b.x, b.max_x()));
    }
    best
}

/// Whether two displays are attached: an edge of positive length shared.
pub fn touch(a: &Rect, b: &Rect) -> bool {
    shared_edge(a, b) > EPSILON
}

/// Whether every tile reaches every other through shared edges, and no
/// two overlap: the arrangements macOS accepts as they are.
pub fn valid(tiles: &[Tile]) -> bool {
    let overlap = tiles
        .iter()
        .enumerate()
        .any(|(i, a)| tiles[i + 1..].iter().any(|b| overlaps(&a.rect, &b.rect)));
    !overlap && connected(tiles)
}

/// Whether every tile reaches every other through shared edges.
pub fn connected(tiles: &[Tile]) -> bool {
    if tiles.is_empty() {
        return true;
    }
    let mut reached = vec![false; tiles.len()];
    reached[0] = true;
    let mut stack = vec![0];
    while let Some(i) = stack.pop() {
        for j in 0..tiles.len() {
            if !reached[j] && touch(&tiles[i].rect, &tiles[j].rect) {
                reached[j] = true;
                stack.push(j);
            }
        }
    }
    reached.into_iter().all(|r| r)
}

/// Where tile `id` goes when dragged so that its top-left corner would be
/// at `to`: the flush spot against another tile nearest to `to`, with
/// aligned edges caught within `magnet`, overlapping no tile, and keeping
/// every tile attached. None when `id` is unknown or no spot keeps the
/// arrangement whole, as with a lone tile.
pub fn snap(tiles: &[Tile], id: DisplayId, to: (f64, f64), magnet: f64) -> Option<Rect> {
    let index = tiles.iter().position(|t| t.id == id)?;
    let moving = &tiles[index];
    let others: Vec<&Tile> = tiles.iter().filter(|t| t.id != id).collect();
    if others.is_empty() {
        return None;
    }
    let (w, h) = (moving.rect.width, moving.rect.height);
    let mut magnetic: Vec<(f64, Rect)> = Vec::new();
    let mut free_spots: Vec<(f64, Rect)> = Vec::new();
    let aligned_y = aligned(&others, h, false);
    let aligned_x = aligned(&others, w, true);
    let dist_sq = |r: Rect| (r.x - to.0).powi(2) + (r.y - to.1).powi(2);
    let make = |x: f64, y: f64| Rect::new(x.round(), y.round(), w, h);
    let mut after = tiles.to_vec();
    let mut is_valid = |rect: Rect| {
        after[index].rect = rect;
        valid(&after)
    };
    for o in &others {
        let o = o.rect;
        // Beside: right of `o`, then left of it, sliding along y.
        for x in [o.max_x(), o.x - w] {
            let shared = MIN_SHARED.min(h).min(o.height);
            let (lo, hi) = (o.y - h + shared, o.max_y() - shared);
            let free = to.1.clamp(lo.min(hi), hi.max(lo));
            for &t in &aligned_y {
                if (lo - EPSILON..=hi + EPSILON).contains(&t) && (t - free).abs() <= magnet {
                    let r = make(x, t);
                    if is_valid(r) {
                        magnetic.push((dist_sq(r), r));
                    }
                }
            }
            let r = make(x, free);
            if is_valid(r) {
                free_spots.push((dist_sq(r), r));
            }
        }
        // Above and below, sliding along x.
        for y in [o.max_y(), o.y - h] {
            let shared = MIN_SHARED.min(w).min(o.width);
            let (lo, hi) = (o.x - w + shared, o.max_x() - shared);
            let free = to.0.clamp(lo.min(hi), hi.max(lo));
            for &t in &aligned_x {
                if (lo - EPSILON..=hi + EPSILON).contains(&t) && (t - free).abs() <= magnet {
                    let r = make(t, y);
                    if is_valid(r) {
                        magnetic.push((dist_sq(r), r));
                    }
                }
            }
            let r = make(free, y);
            if is_valid(r) {
                free_spots.push((dist_sq(r), r));
            }
        }
    }
    free_spots.sort_by(|a, b| a.0.total_cmp(&b.0));
    let best_free = free_spots.first().map(|&(_, r)| r);
    // Keep only magnetic spots within `magnet` of the nearest valid free spot
    // (if one exists) so magnetism never jumps across to an unrelated edge.
    if let Some(rf) = best_free {
        magnetic.retain(|&(_, rm)| (rm.x - rf.x).hypot(rm.y - rf.y) <= magnet + EPSILON);
    }
    magnetic.sort_by(|a, b| a.0.total_cmp(&b.0));
    magnetic.first().map(|&(_, r)| r).or(best_free)
}

/// The positions along one axis an edge of a `size`-long display aligns
/// to: the others' starts, ends and centers. `horizontal` reads x, else y.
fn aligned(others: &[&Tile], size: f64, horizontal: bool) -> Vec<f64> {
    others
        .iter()
        .flat_map(|t| {
            let (start, len) = if horizontal {
                (t.rect.x, t.rect.width)
            } else {
                (t.rect.y, t.rect.height)
            };
            [start, start + len - size, start + (len - size) / 2.]
        })
        .collect()
}

/// `tiles` moved together so that `main` sits at 0,0, as macOS keeps the
/// main display. Unchanged when `main` is unknown.
pub fn normalize(tiles: &[Tile], main: DisplayId) -> Vec<Tile> {
    let Some(m) = tiles.iter().find(|t| t.id == main) else {
        return tiles.to_vec();
    };
    let (dx, dy) = (-m.rect.x, -m.rect.y);
    tiles
        .iter()
        .map(|t| Tile {
            id: t.id,
            rect: t.rect.offset(dx, dy),
        })
        .collect()
}

/// The tile under the pointer. The draft separately holds its legal drop position.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Drag {
    pub id: DisplayId,
    pub from: Rect,
    pub free: Rect,
}

/// The editor: the arrangement as macOS has it (`live`), the one the user
/// is making (`tiles`), the main display of each, and the drag under way.
#[derive(Clone, Debug, PartialEq)]
pub struct Draft {
    live: Vec<Tile>,
    live_main: DisplayId,
    tiles: Vec<Tile>,
    main: DisplayId,
    drag: Option<Drag>,
}

impl Draft {
    /// A draft equal to the live arrangement. `main` is the display at
    /// 0,0; the first tile when none is.
    pub fn new(live: Vec<Tile>, main: Option<DisplayId>) -> Self {
        let main = main
            .filter(|m| live.iter().any(|t| t.id == *m))
            .or_else(|| live.first().map(|t| t.id))
            .unwrap_or_default();
        Self {
            tiles: live.clone(),
            live,
            live_main: main,
            main,
            drag: None,
        }
    }

    /// A fresh read of the displays: kept as the draft when nothing was
    /// changed, else the draft stays and only `live` moves on, unless the
    /// set of displays or any display's size changed, which starts over.
    pub fn update_live(&mut self, live: Vec<Tile>, main: Option<DisplayId>) {
        let same_geometry = live.len() == self.live.len()
            && live.iter().all(|t| {
                self.live
                    .iter()
                    .find(|old| old.id == t.id)
                    .is_some_and(|old| {
                        (old.rect.width - t.rect.width).abs() <= EPSILON
                            && (old.rect.height - t.rect.height).abs() <= EPSILON
                    })
            });
        if !self.changed() || !same_geometry {
            *self = Self::new(live, main);
            return;
        }
        self.live = live;
        self.live_main = main.unwrap_or(self.live_main);
        // Applied: the draft is what macOS has now, and starts from there.
        if !self.changed() {
            *self = Self::new(self.live.clone(), Some(self.live_main));
        }
    }

    pub fn tiles(&self) -> &[Tile] {
        &self.tiles
    }

    pub fn live(&self) -> &[Tile] {
        &self.live
    }

    pub fn main(&self) -> DisplayId {
        self.main
    }

    pub fn drag(&self) -> Option<Drag> {
        self.drag
    }

    /// Whether a display can be dragged: there is another to attach to.
    pub fn arrangeable(&self) -> bool {
        self.tiles.len() >= 2
    }

    pub fn rect(&self, id: DisplayId) -> Option<Rect> {
        self.tiles.iter().find(|t| t.id == id).map(|t| t.rect)
    }

    /// Empty, centered positions beside the other screens that leave the
    /// entire arrangement connected. Targets are identified by their centers.
    pub fn placements(&self, id: DisplayId) -> Vec<Rect> {
        let Some(index) = self.tiles.iter().position(|tile| tile.id == id) else {
            return Vec::new();
        };
        let moving = self.tiles[index].rect;
        let (w, h) = (moving.width, moving.height);
        let mut targets = Vec::new();
        let mut plan = self.tiles.clone();
        for tile in self.tiles.iter().filter(|t| t.id != id) {
            let anchor = tile.rect;
            let x = (anchor.x + (anchor.width - w) / 2.).round();
            let y = (anchor.y + (anchor.height - h) / 2.).round();
            for (left, top) in [
                (anchor.x - w, y),
                (anchor.max_x(), y),
                (x, anchor.y - h),
                (x, anchor.max_y()),
            ] {
                let target = Rect::new(left, top, w, h);
                if moving.contains(target.mid()) || targets.contains(&target) {
                    continue;
                }
                plan[index].rect = target;
                if valid(&plan) {
                    targets.push(target);
                }
            }
        }
        targets
    }

    /// Stage a placement only while it is still offered for this display.
    pub fn place(&mut self, id: DisplayId, target: Rect) -> bool {
        if self.drag.is_some() || !self.placements(id).contains(&target) {
            return false;
        }
        for tile in &mut self.tiles {
            if tile.id == id {
                tile.rect = target;
            }
        }
        true
    }

    /// Start dragging `id`. False when it can't be dragged.
    pub fn begin(&mut self, id: DisplayId) -> bool {
        let Some(from) = self.rect(id).filter(|_| self.arrangeable()) else {
            return false;
        };
        self.drag = Some(Drag {
            id,
            from,
            free: from,
        });
        true
    }

    /// The dragged tile follows the pointer: its top-left corner would be
    /// at `to`, and it takes the snapped spot nearest to that. Returns
    /// its spot.
    pub fn drag_to(&mut self, to: (f64, f64)) -> Option<Rect> {
        let drag = self.drag.as_mut()?;
        drag.free = Rect::new(to.0, to.1, drag.from.width, drag.from.height);
        let rect = snap(&self.tiles, drag.id, to, MAGNET)?;
        for t in &mut self.tiles {
            if t.id == drag.id {
                t.rect = rect;
            }
        }
        Some(rect)
    }

    /// The drag ends where the tile is.
    pub fn end(&mut self) {
        self.drag = None;
    }

    /// The drag ends and the tile goes back where it started.
    pub fn cancel(&mut self) {
        if let Some(drag) = self.drag.take() {
            for t in &mut self.tiles {
                if t.id == drag.id {
                    t.rect = drag.from;
                }
            }
        }
    }

    /// Make `id` the main display: the menu bar goes there on Apply.
    pub fn set_main(&mut self, id: DisplayId) -> bool {
        if self.main == id || !self.tiles.iter().any(|t| t.id == id) {
            return false;
        }
        self.main = id;
        true
    }

    /// Back to the live arrangement.
    pub fn reset(&mut self) {
        self.tiles = self.live.clone();
        self.main = self.live_main;
        self.drag = None;
    }

    /// Whether Apply would change anything: a display moved relative to
    /// the others, or another main display.
    pub fn changed(&self) -> bool {
        !self.moves().is_empty()
    }

    /// The origins Apply sets: the draft with the main display at 0,0,
    /// each display that would end up somewhere else than it is now.
    pub fn moves(&self) -> Vec<(DisplayId, (f64, f64))> {
        normalize(&self.tiles, self.main)
            .into_iter()
            .filter(|t| {
                self.live.iter().find(|l| l.id == t.id).is_none_or(|l| {
                    (l.rect.x - t.rect.x).abs() > EPSILON || (l.rect.y - t.rect.y).abs() > EPSILON
                })
            })
            .map(|t| (t.id, (t.rect.x, t.rect.y)))
            .collect()
    }

    /// The draft as applied: the main display at 0,0.
    pub fn applied(&self) -> Vec<Tile> {
        normalize(&self.tiles, self.main)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tile(id: DisplayId, x: f64, y: f64, w: f64, h: f64) -> Tile {
        Tile {
            id,
            rect: Rect::new(x, y, w, h),
        }
    }

    /// A built-in laptop display at the origin and a 27" monitor right of
    /// it, tops aligned.
    fn desk() -> Vec<Tile> {
        vec![
            tile(1, 0., 0., 1728., 1117.),
            tile(2, 1728., 0., 2560., 1440.),
        ]
    }

    #[test]
    fn empty_positions_center_the_selected_screen_and_only_edit_the_draft() {
        let mut draft = Draft::new(desk(), Some(1));
        let targets = draft.placements(2);
        assert_eq!(targets.len(), 3);
        let above = Rect::new(-416., -1440., 2560., 1440.);
        assert!(targets.contains(&above));
        assert!(draft.place(2, above));
        assert_eq!(draft.rect(2), Some(above));
        assert!(valid(draft.tiles()));
        assert_eq!(draft.live(), desk());
        assert!(!draft.place(2, above));
        draft.reset();
        assert!(!draft.changed());
        assert!(!draft.place(2, Rect::new(0., 0., 2560., 1440.)));
    }

    #[test]
    fn no_empty_position_can_break_a_bridge_or_duplicate_another_target() {
        let mut draft = Draft::new(
            vec![
                tile(1, -100., 0., 100., 100.),
                tile(2, 0., 0., 100., 100.),
                tile(3, 100., 0., 100., 100.),
            ],
            Some(2),
        );
        assert!(draft.placements(2).is_empty());
        let targets = draft.placements(3);
        assert_eq!(targets.len(), 5);
        for (i, target) in targets.iter().enumerate() {
            assert!(!targets[i + 1..].contains(target));
            assert!(draft.place(3, *target));
            assert!(valid(draft.tiles()));
            draft.reset();
        }
        assert!(draft.begin(3));
        assert!(!draft.place(3, targets[0]));
    }

    #[test]
    fn edges_touch_only_along_a_positive_length() {
        let a = Rect::new(0., 0., 100., 100.);
        assert!(touch(&a, &Rect::new(100., 50., 100., 100.)));
        assert!(touch(&a, &Rect::new(-100., 0., 100., 100.)));
        assert!(touch(&a, &Rect::new(20., 100., 50., 50.)));
        // A corner alone.
        assert!(!touch(&a, &Rect::new(100., 100., 50., 50.)));
        // A gap.
        assert!(!touch(&a, &Rect::new(101., 0., 50., 50.)));
        assert!(overlaps(&a, &Rect::new(99., 0., 50., 50.)));
        assert!(!overlaps(&a, &Rect::new(100., 0., 50., 50.)));
    }

    #[test]
    fn a_drag_snaps_flush_against_the_nearest_edge() {
        let tiles = desk();
        // Dragged to float a little left of the laptop, a bit low.
        let rect = snap(&tiles, 2, (-2600., 200.), MAGNET).unwrap();
        assert_eq!(rect.max_x(), 0., "flush with the laptop's left edge");
        assert_eq!(rect.y, 200.);
        // Dragged up above the laptop.
        let rect = snap(&tiles, 2, (-300., -1500.), MAGNET).unwrap();
        assert_eq!(rect.max_y(), 0., "flush with the laptop's top edge");
        assert_eq!(rect.x, -300.);
        // Dragged into the laptop: pushed out to the nearest edge.
        let rect = snap(&tiles, 2, (1000., 300.), MAGNET).unwrap();
        assert!(!overlaps(&rect, &tiles[0].rect));
        assert!(touch(&rect, &tiles[0].rect));
    }

    #[test]
    fn aligned_edges_catch_within_the_magnet() {
        let tiles = desk();
        // Tops 15 pt apart catch top to top.
        let rect = snap(&tiles, 2, (1728., 15.), MAGNET).unwrap();
        assert_eq!((rect.x, rect.y), (1728., 0.));
        // Bottoms 20 pt apart catch bottom to bottom.
        let bottom = 1117. - 1440.;
        let rect = snap(&tiles, 2, (1728., bottom + 20.), MAGNET).unwrap();
        assert_eq!(rect.max_y(), 1117.);
        // Centers 10 pt apart catch center to center.
        let center = (1117. - 1440.) / 2.;
        let rect = snap(&tiles, 2, (1728., center - 10.), MAGNET).unwrap();
        assert_eq!(rect.y, center.round());
        // Past the magnet, the spot is where the user put it.
        let rect = snap(&tiles, 2, (1728., 100.), MAGNET).unwrap();
        assert_eq!(rect.y, 100.);
        // Left edges align for a display dropped above.
        let rect = snap(&tiles, 2, (12., -1500.), MAGNET).unwrap();
        assert_eq!((rect.x, rect.max_y()), (0., 0.));
        // Right edges too.
        let rect = snap(&tiles, 2, (1728. - 2560. - 18., 1200.), MAGNET).unwrap();
        assert_eq!((rect.max_x(), rect.y), (1728., 1117.));
    }

    #[test]
    fn a_snapped_spot_always_shares_a_real_edge() {
        let tiles = desk();
        // Far off a corner: slid back until the shared edge is long enough.
        let rect = snap(&tiles, 2, (1728., -3000.), MAGNET).unwrap();
        assert!(shared_edge(&rect, &tiles[0].rect) >= MIN_SHARED - 0.5);
        let rect = snap(&tiles, 2, (5000., 5000.), MAGNET).unwrap();
        assert!(shared_edge(&rect, &tiles[0].rect) >= MIN_SHARED - 0.5);
    }

    #[test]
    fn spots_are_whole_points() {
        let tiles = desk();
        let rect = snap(&tiles, 2, (1728.4, 333.6), 0.).unwrap();
        assert_eq!((rect.x, rect.y), (1728., 334.));
    }

    #[test]
    fn moving_the_middle_display_never_strands_another() {
        // Laptop, monitor right of it, and a third right of the monitor.
        let tiles = vec![
            tile(1, 0., 0., 1728., 1117.),
            tile(2, 1728., 0., 1920., 1080.),
            tile(3, 3648., 0., 1920., 1080.),
        ];
        assert!(valid(&tiles));
        // Dragging the middle one above the laptop would leave 3 floating.
        let rect = snap(&tiles, 2, (0., -1080.), MAGNET).unwrap();
        let mut after = tiles.clone();
        after[1].rect = rect;
        assert!(valid(&after), "{rect:?}");
        assert!(touch(&rect, &tiles[2].rect), "still holds the third");
    }

    #[test]
    fn a_lone_display_has_nowhere_to_go() {
        let tiles = vec![tile(1, 0., 0., 1728., 1117.)];
        assert_eq!(snap(&tiles, 1, (100., 100.), MAGNET), None);
        assert_eq!(snap(&tiles, 9, (100., 100.), MAGNET), None);
        let mut draft = Draft::new(tiles, Some(1));
        assert!(!draft.arrangeable());
        assert!(!draft.begin(1));
        assert!(!draft.changed());
    }

    #[test]
    fn normalizing_puts_the_main_display_at_the_origin() {
        let tiles = vec![
            tile(1, 0., 0., 1728., 1117.),
            tile(2, 1728., -200., 2560., 1440.),
        ];
        let n = normalize(&tiles, 2);
        assert_eq!((n[1].rect.x, n[1].rect.y), (0., 0.));
        assert_eq!((n[0].rect.x, n[0].rect.y), (-1728., 200.));
        assert_eq!(normalize(&tiles, 7), tiles);
    }

    #[test]
    fn a_draft_drags_resets_and_lists_its_moves() {
        let mut draft = Draft::new(desk(), Some(1));
        assert!(draft.arrangeable());
        assert!(!draft.changed());
        assert!(draft.begin(2));
        // Several moves in one drag snap against where the drag began.
        draft.drag_to((1800., 400.));
        let rect = draft.drag_to((-2560., 10.)).unwrap();
        assert_eq!((rect.x, rect.y), (-2560., 0.));
        draft.end();
        assert!(draft.changed());
        assert_eq!(draft.moves(), vec![(2, (-2560., 0.))]);
        draft.reset();
        assert!(!draft.changed());
        assert_eq!(draft.tiles(), desk().as_slice());
    }

    #[test]
    fn cancel_puts_the_tile_back() {
        let mut draft = Draft::new(desk(), Some(1));
        draft.begin(2);
        draft.drag_to((-2560., 0.));
        draft.cancel();
        assert!(!draft.changed());
        assert_eq!(draft.drag(), None);
    }

    #[test]
    fn set_main_moves_every_display_so_the_new_main_is_at_the_origin() {
        let mut draft = Draft::new(desk(), Some(1));
        assert!(!draft.set_main(1));
        assert!(!draft.set_main(42));
        assert!(draft.set_main(2));
        assert!(draft.changed());
        let mut moves = draft.moves();
        moves.sort_by_key(|m| m.0);
        assert_eq!(moves, vec![(1, (-1728., 0.)), (2, (0., 0.))]);
        let applied = draft.applied();
        assert!(valid(&applied));
        draft.reset();
        assert_eq!(draft.main(), 1);
    }

    #[test]
    fn a_drag_of_the_main_display_moves_the_others_on_apply() {
        // Dragging the laptop (main) to the right of the monitor: on Apply
        // the laptop stays at 0,0 and the monitor goes left of it.
        let mut draft = Draft::new(desk(), Some(1));
        draft.begin(1);
        draft.drag_to((4288., 0.));
        draft.end();
        assert_eq!(draft.moves(), vec![(2, (-2560., 0.))]);
    }

    #[test]
    fn a_fresh_read_replaces_an_unchanged_draft_and_keeps_a_changed_one() {
        let mut draft = Draft::new(desk(), Some(1));
        let moved = vec![
            tile(1, 0., 0., 1728., 1117.),
            tile(2, 1728., 100., 2560., 1440.),
        ];
        draft.update_live(moved.clone(), Some(1));
        assert_eq!(draft.tiles(), moved.as_slice());
        // A change of the user's survives a read.
        draft.begin(2);
        draft.drag_to((-2560., 0.));
        draft.end();
        draft.update_live(desk(), Some(1));
        assert!(draft.changed());
        // Another set of displays starts over.
        draft.update_live(vec![tile(1, 0., 0., 1728., 1117.)], Some(1));
        assert!(!draft.changed());
        assert_eq!(draft.tiles().len(), 1);
    }

    #[test]
    fn three_displays_can_stack_and_align() {
        let tiles = vec![
            tile(1, 0., 0., 1728., 1117.),
            tile(2, 1728., 0., 1920., 1080.),
            tile(3, -1920., 0., 1920., 1080.),
        ];
        let mut draft = Draft::new(tiles, Some(1));
        draft.begin(3);
        // Dropped above the laptop, left edges 10 pt apart.
        let rect = draft.drag_to((10., -1100.)).unwrap();
        assert_eq!((rect.x, rect.max_y()), (0., 0.));
        draft.end();
        assert!(valid(&draft.applied()));
    }

    #[test]
    fn magnetic_alignment_does_not_reject_a_valid_three_display_bridge() {
        // Two fixed 100x100 tiles at (-100,-80) and (20,80); an 80x80 bridge
        // at (-60,20) touches both. Aligning x to -80 (within 24 pt magnet)
        // would drop the contact with (20,80), so snap falls back to (-60,20).
        let tiles = vec![
            tile(1, -100., -80., 100., 100.),
            tile(2, 20., 80., 100., 100.),
            tile(3, -60., 20., 80., 80.),
        ];
        assert!(valid(&tiles));
        let snapped = snap(&tiles, 3, (-60., 20.), MAGNET).expect("valid bridge spot");
        assert_eq!(snapped, Rect::new(-60., 20., 80., 80.));
    }

    #[test]
    fn a_resolution_change_resets_an_in_progress_draft() {
        let mut draft = Draft::new(desk(), Some(1));
        draft.begin(2);
        draft.drag_to((-2560., 0.));
        draft.end();
        assert!(draft.changed());
        let resized = vec![
            tile(1, 0., 0., 1728., 1117.),
            tile(2, 1728., 0., 1920., 1080.),
        ];
        draft.update_live(resized.clone(), Some(1));
        assert!(!draft.changed());
        assert_eq!(draft.tiles(), resized.as_slice());
    }

    #[test]
    fn closer_valid_magnetic_position_beats_farther_magnetic_position() {
        // Fixed 100x100 at (0,0), moving 80x60 dragged to (41, 41):
        // Right edge aligned bottom = (100, 40) -> dist^2 = 59^2 + 1^2 = 3482.
        // Bottom edge aligned right = (20, 100) -> dist^2 = 21^2 + 59^2 = 3922.
        // The closer valid magnetic position (100, 40) must win.
        let tiles = vec![tile(1, 0., 0., 100., 100.), tile(2, 100., 0., 80., 60.)];
        let snapped = snap(&tiles, 2, (41., 41.), MAGNET).unwrap();
        assert_eq!(snapped, Rect::new(100., 40., 80., 60.));
    }

    #[test]
    fn snap_ranks_after_rounding_and_never_jumps_beyond_magnet() {
        // Fixed 100x100 at (0,0), moving 80x59: center alignment is y=20.5,
        // which rounds to y=21. Dragged to (100, 10.4), rounded (100, 0)
        // is closer (10.4 pt) than rounded (100, 21) (10.6 pt).
        let tiles = vec![tile(1, 0., 0., 100., 100.), tile(2, 100., 0., 80., 59.)];
        let snapped = snap(&tiles, 2, (100., 10.4), MAGNET).unwrap();
        assert_eq!(snapped, Rect::new(100., 0., 80., 59.));

        // Never jump > magnet from the nearest valid free spot to an aligned
        // spot on a different edge (even if both are similar distance to `to`).
        let tiles = vec![tile(1, 0., 0., 100., 100.), tile(2, 100., 0., 80., 80.)];
        let to = (40., 40.);
        let snapped = snap(&tiles, 2, to, MAGNET).unwrap();
        // Nearest free spot is (100, 40) or (40, 100); both are 60 pt from (40, 40),
        // and aligned (100, 20) / (20, 100) are within 20 pt of their own edge's free
        // spot, while jumping from (100, 40) to (20, 100) would be ~100 pt.
        let free_a = (100.0_f64, 40.0_f64);
        let free_b = (40.0_f64, 100.0_f64);
        let d_min = (snapped.x - free_a.0)
            .hypot(snapped.y - free_a.1)
            .min((snapped.x - free_b.0).hypot(snapped.y - free_b.1));
        assert!(d_min <= MAGNET + EPSILON, "jumped {d_min} pt: {snapped:?}");
    }
}
