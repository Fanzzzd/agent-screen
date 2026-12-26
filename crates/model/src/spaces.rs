//! Whether every display shares one macOS Space: "Displays have separate
//! Spaces" off in System Settings > Desktop & Dock > Mission Control, as
//! many `AeroSpace` users run it. Then a desktop switch on the user's screen
//! switches every Agent Display too, and the agents' windows would leave
//! their displays. Agent Screen says so, to the agent at `create_display`
//! and to the user once, on a card, and moves the windows to the desktop
//! now shown (`stray_moves`). It never changes the setting, which takes a
//! logout, and never switches a Space.

use crate::model::Rect;
#[cfg(not(test))]
use crate::prelude::*;
/// What macOS says of its Spaces, read without changing anything: the
/// window server's Space management mode (1 with separate Spaces, 0
/// without), the display identifiers of its managed Spaces list, and the
/// `com.apple.spaces spans-displays` setting. Each is None when unread.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Facts {
    pub mode: Option<i32>,
    pub entries: Option<Vec<String>>,
    pub spans_displays: Option<bool>,
}

impl Facts {
    /// Whether the displays share one Space now. The window server's live
    /// answer goes first: the setting changes only at the next login, so
    /// it decides only when the window server gives none. Its Spaces list
    /// then has one entry, "Main", for every display.
    pub fn shared(&self) -> bool {
        match self.mode {
            Some(1) => return false,
            Some(0) => return true,
            _ => {}
        }
        match self.entries.as_deref() {
            Some([only]) if only.eq_ignore_ascii_case("main") => true,
            Some(entries) if !entries.is_empty() => false,
            _ => self.spans_displays == Some(true),
        }
    }
}

/// One display's Spaces as the window server lists them: its identifier
/// (a display UUID, or "Main" for every display while they share one
/// Space), the Space it shows, and its desktops the user can switch to
/// (type 0), without fullscreen Spaces or ones an app made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisplaySpaces {
    pub uuid: String,
    pub current: u64,
    pub user_spaces: Vec<u64>,
}

/// Desktop Spaces eligible for a return. macOS can move an unplugged
/// monitor's desktops onto an Agent Display. Only a lone "Main" entry
/// represents a shared desktop across all displays.
pub fn user_desktops(displays: &[DisplaySpaces], active_users: &[String]) -> Vec<u64> {
    if let [only] = displays
        && only.uuid.eq_ignore_ascii_case("main")
    {
        return only.user_spaces.clone();
    }
    displays
        .iter()
        .filter(|d| {
            active_users
                .iter()
                .any(|uuid| uuid.eq_ignore_ascii_case(&d.uuid))
        })
        .flat_map(|d| d.user_spaces.iter().copied())
        .collect()
}

/// A window recorded on a live Agent Display: the display's UUID and the
/// Spaces that hold the window now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub window: u32,
    pub display_uuid: String,
    pub window_spaces: Vec<u64>,
}

/// Which recorded windows sit on a Space their Agent Display doesn't show,
/// and the Space to move each to: the one that display shows. A Space
/// switch strands them so while the displays share one Space, and a
/// display change can when macOS moves a gone display's Spaces onto an
/// Agent Display. Matched by UUID, or to the one "Main" entry while the
/// displays share one Space. A window on no Space, its app
/// ordered it out; one on a Space some display shows, the user or the
/// agent can see it: neither moves. Nor does a window whose display shows
/// a fullscreen Space or one an app made, where it would be lost.
pub fn stray_moves(displays: &[DisplaySpaces], candidates: &[Candidate]) -> Vec<(u32, u64)> {
    let shown: rustc_hash::FxHashSet<u64> = displays.iter().map(|d| d.current).collect();
    candidates
        .iter()
        .filter(|c| !c.window_spaces.is_empty())
        .filter(|c| !c.window_spaces.iter().any(|s| shown.contains(s)))
        .filter_map(|c| Some((c.window, target_space(displays, &c.display_uuid)?)))
        .collect()
}

/// The Space a window moves to so it shows on the display `display_uuid`:
/// the one that display shows, matched by UUID in any case, or the one
/// "Main" entry while the displays share one Space. None when the window
/// server doesn't list the display, or when the display shows a fullscreen
/// Space or one an app made, where the window would be lost.
pub fn target_space(displays: &[DisplaySpaces], display_uuid: &str) -> Option<u64> {
    let main = match displays {
        [only] if only.uuid.eq_ignore_ascii_case("main") => Some(only),
        _ => None,
    };
    let target = displays
        .iter()
        .find(|d| d.uuid.eq_ignore_ascii_case(display_uuid))
        .or(main)?;
    target
        .user_spaces
        .contains(&target.current)
        .then_some(target.current)
}

/// Whether macOS reports a single shared Space list (`"Main"`) spanning all
/// displays.
pub fn is_shared_spaces(displays: &[DisplaySpaces]) -> bool {
    matches!(displays, [only] if only.uuid.eq_ignore_ascii_case("main"))
}

fn contains_rect(outer: Rect, inner: Rect) -> bool {
    outer.width > 0.0
        && outer.height > 0.0
        && inner.x >= outer.x
        && inner.y >= outer.y
        && inner.max_x() <= outer.max_x()
        && inner.max_y() <= outer.max_y()
}

/// Whether a cached per-display `clip` unambiguously covers `rect` without
/// re-querying the window's Space: `rect` intersects `clip` and does not
/// intersect any other online display whose bounds fall outside `clip`.
pub fn clip_covers_exclusively(clip: Rect, rect: Rect, online: &[(String, Rect)]) -> bool {
    if clip.width <= 0.0 || clip.height <= 0.0 || rect.width <= 0.0 || rect.height <= 0.0 {
        return false;
    }
    if !clip.intersects(&rect) {
        return false;
    }
    !online.iter().any(|(_, bounds)| {
        bounds.width > 0.0
            && bounds.height > 0.0
            && !contains_rect(clip, *bounds)
            && bounds.intersects(&rect)
    })
}

/// What `window_display_bounds` last said of a window at `card`, for when it
/// can't say.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ConfirmedClip {
    /// Counts the display changes so far.
    pub display_stamp: u64,
    pub card: Rect,
    pub clip: Rect,
}

impl ConfirmedClip {
    /// The clip for the window at `card` now. It holds for a window that
    /// didn't move, shown or not, and for one still in part on its display.
    pub fn still_holds(&self, display_stamp: u64, card: Rect) -> Option<Rect> {
        let shown = self.clip.width > 0.0 && self.clip.height > 0.0;
        (self.display_stamp == display_stamp
            && (self.card == card || shown && self.clip.intersects(&card)))
        .then_some(self.clip)
    }
}

/// The bounds of the online display(s) whose current Space holds a window,
/// in global top-left coordinates.
///
/// Under separate Spaces per display, macOS clips a window to the display whose
/// Space it lives on even when the window's frame overhangs an adjacent display.
/// Returns:
/// - `None` when no per-display clip applies (shared-Space mode with the window
///   on the current Space, missing Space info, or an empty `window_spaces` list
///   before `WindowServer` finishes assigning a freshly ordered window).
/// - `Some(Rect::default())` when the window's Spaces match no currently shown
///   Space (for example, on an inactive desktop Space). `WindowServer` leaves a
///   display out of its list for a moment as displays change; until every online
///   display is in it, no match means `None`.
/// - `Some(bounds)` when separate Spaces restrict the window to the matched
///   online display(s).
pub fn window_display_bounds(
    displays: &[DisplaySpaces],
    online: &[(String, Rect)],
    window_spaces: &[u64],
) -> Option<Rect> {
    if displays.is_empty() || window_spaces.is_empty() {
        return None;
    }
    if is_shared_spaces(displays) {
        return (!window_spaces.contains(&displays[0].current)).then(Rect::default);
    }
    let mut any_shown = false;
    let mut visible: Option<Rect> = None;
    for display in displays {
        if !window_spaces.contains(&display.current) {
            continue;
        }
        any_shown = true;
        if let Some((_, bounds)) = online
            .iter()
            .find(|(uuid, _)| uuid.eq_ignore_ascii_case(&display.uuid))
        {
            visible = Some(visible.map_or(*bounds, |acc| acc.union(bounds)));
        }
    }
    if any_shown {
        return visible;
    }
    let complete = online.iter().all(|(uuid, _)| {
        displays
            .iter()
            .any(|display| display.uuid.eq_ignore_ascii_case(uuid))
    });
    complete.then(Rect::default)
}

/// The moves asked of the window server, so that a window macOS won't
/// move is asked once per target Space, not at every look.
#[derive(Clone, Debug, Default)]
pub struct MoveTracker {
    asked: rustc_hash::FxHashMap<u32, u64>,
}

impl MoveTracker {
    /// Of `moves`, this look's `stray_moves`, the ones not asked yet,
    /// which now count as asked. A window missing from `moves`, back on
    /// a shown Space or no longer recorded, is forgotten, so it moves
    /// again when it strays again; a new target Space asks again.
    pub fn wanted(&mut self, moves: &[(u32, u64)]) -> Vec<(u32, u64)> {
        self.asked
            .retain(|window, space| moves.contains(&(*window, *space)));
        moves
            .iter()
            .copied()
            .filter(|&(window, space)| self.asked.insert(window, space) != Some(space))
            .collect()
    }

    /// Clear a pending entry when a move was skipped before submission
    /// (for example due to a concurrent Space switch or Takeover), so a
    /// later pass can retry if the window still needs it.
    pub fn forget(&mut self, window: u32, space: u64) {
        if self.asked.get(&window) == Some(&space) {
            self.asked.remove(&window);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(mode: Option<i32>, entries: Option<&[&str]>, spans: Option<bool>) -> Facts {
        Facts {
            mode,
            entries: entries.map(|e| e.iter().map(ToString::to_string).collect()),
            spans_displays: spans,
        }
    }

    fn display(uuid: &str, current: u64, user: &[u64]) -> DisplaySpaces {
        DisplaySpaces {
            uuid: uuid.into(),
            current,
            user_spaces: user.to_vec(),
        }
    }

    fn candidate(window: u32, uuid: &str, spaces: &[u64]) -> Candidate {
        Candidate {
            window,
            display_uuid: uuid.into(),
            window_spaces: spaces.to_vec(),
        }
    }

    fn separate() -> Vec<DisplaySpaces> {
        vec![
            display("BUILTIN-UUID", 1, &[1, 2]),
            display("AGENT-UUID", 10, &[10, 11]),
        ]
    }

    #[test]
    fn a_return_skips_a_desktop_migrated_to_an_agent_display() {
        let users = ["builtin-uuid".into()];
        let migrated = [
            display("BUILTIN-UUID", 1, &[1, 2]),
            display("AGENT-UUID", 10, &[10, 42]),
            display("OFFLINE-UUID", 9, &[9]),
        ];
        assert_eq!(user_desktops(&migrated, &users), vec![1, 2]);
        let shared = [display("Main", 1, &[1, 42])];
        assert_eq!(user_desktops(&shared, &users), vec![1, 42]);
        let mixed = [display("Main", 42, &[42]), migrated[0].clone()];
        assert_eq!(user_desktops(&mixed, &users), vec![1, 2]);
    }

    #[test]
    fn a_window_on_a_hidden_space_moves_to_its_displays_current_space() {
        let moves = stray_moves(&separate(), &[candidate(7, "agent-uuid", &[11])]);
        assert_eq!(moves, vec![(7, 10)]);
    }

    #[test]
    fn with_one_shared_space_a_window_moves_to_mains_current_space() {
        let displays = vec![display("Main", 3, &[3, 4])];
        let moves = stray_moves(&displays, &[candidate(7, "AGENT-UUID", &[4])]);
        assert_eq!(moves, vec![(7, 3)]);
    }

    #[test]
    fn a_window_on_any_shown_space_stays() {
        let displays = separate();
        // On its own display's Space, and on the user's.
        assert!(stray_moves(&displays, &[candidate(7, "AGENT-UUID", &[10])]).is_empty());
        assert!(stray_moves(&displays, &[candidate(7, "AGENT-UUID", &[1])]).is_empty());
        // On every Space, the shown ones too.
        assert!(stray_moves(&displays, &[candidate(7, "AGENT-UUID", &[2, 1, 11])]).is_empty());
    }

    #[test]
    fn a_window_on_no_space_stays() {
        assert!(stray_moves(&separate(), &[candidate(7, "AGENT-UUID", &[])]).is_empty());
    }

    #[test]
    fn a_display_showing_a_fullscreen_or_app_made_space_takes_no_window() {
        // Space 12 is the Agent Display's current, but no user desktop.
        let displays = vec![
            display("BUILTIN-UUID", 1, &[1]),
            display("AGENT-UUID", 12, &[10, 11]),
        ];
        assert!(stray_moves(&displays, &[candidate(7, "AGENT-UUID", &[11])]).is_empty());
        let shared = vec![display("Main", 5, &[3, 4])];
        assert!(stray_moves(&shared, &[candidate(7, "AGENT-UUID", &[4])]).is_empty());
    }

    #[test]
    fn a_display_the_window_server_doesnt_list_takes_no_window() {
        assert!(stray_moves(&separate(), &[candidate(7, "OTHER-UUID", &[11])]).is_empty());
        // "Main" stands for every display only when it is the one entry.
        let displays = vec![display("Main", 3, &[3, 4]), display("B-UUID", 8, &[8])];
        assert!(stray_moves(&displays, &[candidate(7, "AGENT-UUID", &[4])]).is_empty());
    }

    #[test]
    fn the_target_space_is_the_one_the_display_shows() {
        // Separate Spaces, matched in any case.
        assert_eq!(target_space(&separate(), "AGENT-UUID"), Some(10));
        assert_eq!(target_space(&separate(), "agent-uuid"), Some(10));
        assert_eq!(target_space(&separate(), "builtin-uuid"), Some(1));
        // One shared Space: "Main" stands for every display.
        let shared = vec![display("main", 3, &[3, 4])];
        assert_eq!(target_space(&shared, "AGENT-UUID"), Some(3));
        // Unlisted, with more than one entry.
        assert_eq!(target_space(&separate(), "OTHER-UUID"), None);
        let two = vec![display("Main", 3, &[3]), display("B-UUID", 8, &[8])];
        assert_eq!(target_space(&two, "AGENT-UUID"), None);
        assert_eq!(target_space(&[], "AGENT-UUID"), None);
    }

    #[test]
    fn the_target_space_is_never_a_fullscreen_one() {
        let displays = vec![
            display("BUILTIN-UUID", 1, &[1]),
            display("AGENT-UUID", 12, &[10, 11]),
        ];
        assert_eq!(target_space(&displays, "AGENT-UUID"), None);
        assert_eq!(target_space(&displays, "BUILTIN-UUID"), Some(1));
        let shared = vec![display("Main", 5, &[3, 4])];
        assert_eq!(target_space(&shared, "AGENT-UUID"), None);
    }

    #[test]
    fn the_tracker_asks_each_move_once() {
        let mut tracker = MoveTracker::default();
        assert_eq!(tracker.wanted(&[(7, 10), (8, 10)]), vec![(7, 10), (8, 10)]);
        // macOS didn't move them: not asked again.
        assert!(tracker.wanted(&[(7, 10), (8, 10)]).is_empty());
        // The display shows another Space: asked for that one.
        assert_eq!(tracker.wanted(&[(7, 20), (8, 10)]), vec![(7, 20)]);
    }

    #[test]
    fn the_tracker_forgets_a_window_that_came_back() {
        let mut tracker = MoveTracker::default();
        assert_eq!(tracker.wanted(&[(7, 10)]), vec![(7, 10)]);
        // Back on a shown Space, or no longer recorded.
        assert!(tracker.wanted(&[]).is_empty());
        // It strays again to the same Space: asked again.
        assert_eq!(tracker.wanted(&[(7, 10)]), vec![(7, 10)]);
    }

    #[test]
    fn the_tracker_retries_a_move_that_was_skipped_before_submission() {
        let mut tracker = MoveTracker::default();
        assert_eq!(tracker.wanted(&[(7, 10)]), vec![(7, 10)]);
        // A different target Space doesn't clear the newer entry.
        tracker.forget(7, 99);
        assert!(tracker.wanted(&[(7, 10)]).is_empty());
        // Matching (window, space) clears so the next pass asks again.
        tracker.forget(7, 10);
        assert_eq!(tracker.wanted(&[(7, 10)]), vec![(7, 10)]);
    }

    #[test]
    fn the_window_servers_mode_decides_first() {
        for spans in [None, Some(false), Some(true)] {
            for entries in [None, Some(&["Main"][..]), Some(&["A-UUID", "B-UUID"][..])] {
                assert!(!facts(Some(1), entries, spans).shared());
                assert!(facts(Some(0), entries, spans).shared());
            }
        }
    }

    #[test]
    fn without_a_mode_one_main_entry_means_shared() {
        assert!(facts(None, Some(&["Main"]), None).shared());
        assert!(facts(Some(7), Some(&["main"]), Some(false)).shared());
        assert!(!facts(None, Some(&["37D8832A-2D66"]), Some(true)).shared());
        assert!(!facts(None, Some(&["A-UUID", "B-UUID"]), Some(true)).shared());
        assert!(!facts(None, Some(&["Main", "B-UUID"]), None).shared());
    }

    #[test]
    fn the_setting_decides_only_when_the_window_server_says_nothing() {
        assert!(facts(None, None, Some(true)).shared());
        assert!(facts(None, Some(&[]), Some(true)).shared());
        assert!(!facts(None, None, Some(false)).shared());
        assert!(!facts(None, None, None).shared());
        assert!(!Facts::default().shared());
    }

    #[test]
    fn separate_spaces_clip_a_window_to_its_shown_displays_bounds() {
        let builtin = Rect::new(0., 0., 1512., 982.);
        let external = Rect::new(1512., 0., 2560., 1440.);
        let online = [
            ("builtin-uuid".into(), builtin),
            ("external-uuid".into(), external),
        ];
        let displays = [
            display("BUILTIN-UUID", 1, &[1, 2]),
            display("EXTERNAL-UUID", 3187, &[3187]),
        ];
        assert_eq!(
            window_display_bounds(&displays, &online, &[1]),
            Some(builtin)
        );
        assert_eq!(
            window_display_bounds(&displays, &online, &[3187]),
            Some(external)
        );
        // Fullscreen space (99) is still `current` for the built-in display.
        let fs = [
            display("BUILTIN-UUID", 99, &[1]),
            display("EXTERNAL-UUID", 3187, &[3187]),
        ];
        assert_eq!(window_display_bounds(&fs, &online, &[1, 99]), Some(builtin));
        // On an inactive Space only: empty clip disables visibility.
        assert_eq!(
            window_display_bounds(&displays, &online, &[2]),
            Some(Rect::default())
        );
        // The window's display isn't listed yet: unknown, not hidden.
        assert_eq!(
            window_display_bounds(&displays[..1], &online, &[3187]),
            None
        );
        // Freshly ordered window with no Space list yet: do not clip falsely.
        assert_eq!(window_display_bounds(&displays, &online, &[]), None);
        // Shared Spaces ("Main"): spans all displays when on the current Space.
        let shared = [display("Main", 1, &[1, 2])];
        assert!(is_shared_spaces(&shared));
        assert!(!is_shared_spaces(&displays));
        assert_eq!(window_display_bounds(&shared, &online, &[1]), None);
        assert_eq!(
            window_display_bounds(&shared, &online, &[2]),
            Some(Rect::default())
        );
    }

    #[test]
    fn a_confirmed_clip_stands_until_the_window_or_the_displays_move() {
        let laptop = Rect::new(0., 0., 1512., 982.);
        let beyond = Rect::new(1528., 200., 900., 600.);
        let across = Rect::new(1400., 200., 900., 600.);
        let hidden = ConfirmedClip {
            display_stamp: 3,
            card: beyond,
            clip: laptop,
        };
        // Wholly past the display that shows it, the window stays hidden.
        assert_eq!(hidden.still_holds(3, beyond), Some(laptop));
        assert_eq!(hidden.still_holds(3, across), Some(laptop));
        assert_eq!(hidden.still_holds(3, beyond.offset(40., 0.)), None);
        assert_eq!(hidden.still_holds(4, beyond), None);
        // On a Space no display shows, likewise.
        let nowhere = ConfirmedClip {
            clip: Rect::default(),
            ..hidden
        };
        assert_eq!(nowhere.still_holds(3, beyond), Some(Rect::default()));
        assert_eq!(nowhere.still_holds(3, across), None);
        assert_eq!(nowhere.still_holds(3, beyond.offset(-1600., -300.)), None);
    }

    #[test]
    fn clip_cache_holds_single_display_edge_drags_and_invalidates_cross_display_overlap() {
        let laptop = Rect::new(0., 0., 1512., 982.);
        let external = Rect::new(1512., 0., 2560., 1440.);
        let agent = Rect::new(1512., -800., 1280., 800.);
        let single_with_agent = [("laptop".into(), laptop), ("agent".into(), agent)];
        // Dragging partially off the outer left edge of a single physical display still hits cache.
        let off_left = Rect::new(-120., 200., 700., 500.);
        assert!(clip_covers_exclusively(
            laptop,
            off_left,
            &single_with_agent
        ));

        // Dual displays side by side: card wholly on external hits cache, straddling misses.
        let dual = [
            ("laptop".into(), laptop),
            ("external".into(), external),
            ("agent".into(), agent),
        ];
        let on_external = Rect::new(1528., 200., 900., 600.);
        assert!(clip_covers_exclusively(external, on_external, &dual));
        assert!(!clip_covers_exclusively(laptop, on_external, &dual));
        let straddling = Rect::new(1400., 200., 900., 600.);
        assert!(!clip_covers_exclusively(external, straddling, &dual));
        assert!(!clip_covers_exclusively(laptop, straddling, &dual));

        // Stacked monitors: title bar on top screen and picture on bottom screen invalidates cache.
        let top = Rect::new(0., -1080., 1920., 1080.);
        let stacked = [("top".into(), top), ("bottom".into(), laptop)];
        let title_on_top = Rect::new(200., -24., 800., 500.);
        assert!(!clip_covers_exclusively(laptop, title_on_top, &stacked));

        // Mirrored displays share bounds and do not cause false cache misses.
        let mirrored = [("primary".into(), laptop), ("mirror".into(), laptop)];
        assert!(clip_covers_exclusively(
            laptop,
            Rect::new(100., 100., 800., 500.),
            &mirrored
        ));

        // Empty clip never validates even when the card straddles (0, 0).
        assert!(!clip_covers_exclusively(
            Rect::default(),
            Rect::new(-100., -100., 400., 400.),
            &dual
        ));
    }
}
