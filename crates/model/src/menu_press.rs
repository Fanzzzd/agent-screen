//! A press on a menu item of an Electron app (issue #39, ADR 0013's "Menu
//! items of Electron apps"). `AppKit` runs an accessibility press with no
//! current event, and Electron reads anything but a mouse click as the
//! item's keyboard shortcut (`triggeredByAccelerator`). Apps that drop
//! shortcuts while a text field has focus then ignore the press. Only a
//! real click on the open menu reaches the item as a click, and that takes
//! the user's pointer, so it goes through the Input Queue.

use crate::model::Rect;
#[cfg(not(test))]
use crate::prelude::*;

/// How a press on a menu item goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    /// Accessibility's `AXPress`, in the background.
    Press,
    /// A real click on the Agent Display's menu bar and the open menu,
    /// once the user allows it.
    RealClick,
}

/// What the app and the agent's call say about one press.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts about one press"
)]
pub struct Press {
    /// An item of the app's own menu bar, not of a context or pop-up menu.
    pub in_menu_bar: bool,
    /// Under the Apple menu, which is the system's, not the app's.
    pub apple_menu: bool,
    pub electron: bool,
    /// The item reads enabled now, with the app perhaps in the background.
    pub enabled: bool,
    /// The app's focused element takes text.
    pub editing: bool,
    /// The call's `real_input`, if it said.
    pub real_input: Option<bool>,
}

impl Press {
    /// A real click only for an item of an Electron app's own menu bar:
    /// asked for with `real_input: true`, or by default while a text field
    /// has focus, where the press would arrive as an ignored shortcut.
    /// Electron apps may enable items only once they are in front, so
    /// `real_input: true` leaves `enabled` to the open menu.
    pub fn route(&self) -> Route {
        let eligible = self.electron && self.in_menu_bar && !self.apple_menu;
        match self.real_input {
            _ if !eligible => Route::Press,
            Some(true) => Route::RealClick,
            Some(false) => Route::Press,
            None if self.editing && self.enabled => Route::RealClick,
            None => Route::Press,
        }
    }
}

/// Where to click a menu bar title on the Agent Display's own menu bar.
/// macOS lays out every display's menu bar from its left edge, so a title
/// accessibility places at `title` on the display `screen` sits at the
/// same offset on `display`. A title already on `display` stays put.
pub fn title_point(title: Rect, screen: Rect, display: Rect) -> Option<(f64, f64)> {
    let (x, y) = title.mid();
    let (dx, dy) = if display.contains((x, y)) {
        (0.0, 0.0)
    } else {
        (display.x - screen.x, display.y - screen.y)
    };
    let at = (x + dx, y + dy);
    // On the menu bar, which is at most a notch's height tall.
    (display.contains(at) && at.1 - display.y < 40.0).then_some(at)
}

/// A menu the click opened lies wholly on the Agent Display, so the item
/// clicked next is there and not on the user's screen.
pub fn on_display(menu: Rect, display: Rect) -> bool {
    menu.width > 0.0
        && menu.height > 0.0
        && menu.x >= display.x
        && menu.y >= display.y
        && menu.max_x() <= display.max_x() + 0.5
        && menu.max_y() <= display.max_y() + 0.5
}

/// Whether a menu with this frame is on a screen. A closed menu has no
/// size, except a closed submenu of an Electron app, which reports 10×10
/// at the main screen's bottom left (#39).
pub fn is_open(menu: Rect) -> bool {
    menu.width > 10.0 && menu.height > 10.0
}

/// The open menus of an app's menu bar, from one look at all of them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenMenus<M> {
    pub open: Vec<M>,
    /// The app gave no answer for part of its menu bar, so a menu that is
    /// not in `open` may be open all the same.
    pub unread: bool,
}

/// Whether an app has a menu open on one display.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuState<M> {
    Open(M),
    Closed,
    Unknown,
}

impl<M> OpenMenus<(M, Rect)> {
    pub fn on(&self, display: Rect) -> MenuState<&M> {
        let here = self
            .open
            .iter()
            .find(|(_, frame)| on_display(*frame, display));
        match here {
            Some((menu, _)) => MenuState::Open(menu),
            None if self.unread => MenuState::Unknown,
            None => MenuState::Closed,
        }
    }

    /// Whether a menu is open anywhere but on `display`, as one the user
    /// opened on their own screen is.
    pub fn off(&self, display: Rect) -> MenuState<()> {
        let users = |(_, frame): &(M, Rect)| !on_display(*frame, display);
        if self.open.iter().any(users) {
            MenuState::Open(())
        } else if self.unread {
            MenuState::Unknown
        } else {
            MenuState::Closed
        }
    }
}

/// A point of `display` that none of `menus` covers, for letting a button
/// go without choosing an item. None when they cover all it looks at, and
/// for a display that is gone, whose bounds are empty.
pub fn point_off_menus(display: Rect, menus: &[Rect]) -> Option<(f64, f64)> {
    const CELLS: u32 = 8;
    let along = |start: f64, length: f64, cell: u32| {
        start + length * (f64::from(cell) + 0.5) / f64::from(CELLS)
    };
    (0..CELLS * CELLS)
        .map(|cell| {
            (
                along(display.x, display.width, cell % CELLS),
                along(display.y, display.height, cell / CELLS),
            )
        })
        .find(|at| display.contains(*at) && !covered(menus, *at))
}

/// Whether one of `menus` is at `at`.
pub fn covered(menus: &[Rect], at: (f64, f64)) -> bool {
    menus.iter().any(|menu| menu.contains(at))
}

/// One level of a menu path: the item, among the titles its menu had when
/// the agent chose it. An empty title is a separator or an untitled item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuStep {
    siblings: Vec<String>,
    index: usize,
}

/// Why a live menu has no item a step can safely stand for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Miss {
    /// No item has the title.
    Gone,
    /// Items share the title, now or when the agent chose, and the menu
    /// changed since: nothing says which one was meant.
    Ambiguous,
}

impl MenuStep {
    /// None unless `index` names a titled item of `siblings`.
    pub fn new(siblings: Vec<String>, index: usize) -> Option<Self> {
        siblings
            .get(index)
            .is_some_and(|title| !title.is_empty())
            .then_some(Self { siblings, index })
    }

    pub fn title(&self) -> &str {
        &self.siblings[self.index]
    }

    /// Where the item was when the agent chose it.
    pub fn index(&self) -> usize {
        self.index
    }

    /// Where the item is among the titles `live` its menu has now. Apps
    /// rebuild their menus, as Electron apps do when a window takes focus,
    /// so a unique title counts wherever it moved. Titles match exactly.
    pub fn find(&self, live: &[String]) -> Result<usize, Miss> {
        let mut places = live
            .iter()
            .enumerate()
            .filter(|(_, title)| *title == self.title())
            .map(|(index, _)| index);
        let first = places.next().ok_or(Miss::Gone)?;
        if places.next().is_none() && self.twin().is_none() {
            Ok(first)
        } else if live == self.siblings {
            Ok(self.index)
        } else {
            Err(Miss::Ambiguous)
        }
    }

    /// Which of the items sharing its title this one is, from 1. None for
    /// a title of its own.
    fn twin(&self) -> Option<usize> {
        let same = |titles: &[String]| titles.iter().filter(|t| *t == self.title()).count();
        (same(&self.siblings) > 1).then(|| same(&self.siblings[..=self.index]))
    }
}

/// An item of an app's menu bar, from the menu bar title down to the item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuPath {
    apple_menu: bool,
    steps: Vec<MenuStep>,
}

impl MenuPath {
    /// None unless `steps` names a title and at least one item below it.
    pub fn new(apple_menu: bool, steps: Vec<MenuStep>) -> Option<Self> {
        (steps.len() >= 2).then_some(Self { apple_menu, steps })
    }

    /// Under the Apple menu, which is the system's, not the app's.
    pub fn is_apple_menu(&self) -> bool {
        self.apple_menu
    }

    pub fn steps(&self) -> &[MenuStep] {
        &self.steps
    }

    pub fn titles(&self) -> Vec<&str> {
        self.steps.iter().map(MenuStep::title).collect()
    }

    /// The path as people read it: `Go > Previous view`.
    pub fn label(&self) -> String {
        self.titles().join(" > ")
    }

    /// Names the item across rebuilds of its menu: the same item pressed
    /// again gives the same token, whatever came or went around it. An item
    /// that shares its title is found only in the menu it was listed in, so
    /// its token holds for that menu alone. The other titles go in as a
    /// hash: they can name the user's files.
    pub fn token(&self) -> String {
        let steps: Vec<String> = self
            .steps
            .iter()
            .map(|step| match step.twin() {
                Some(nth) => {
                    let menu = crate::direct_input::fnv1a64(step.siblings.join("\n").as_bytes());
                    format!("{:?}#{nth}@{menu:016x}", step.title())
                }
                None => format!("{:?}", step.title()),
            })
            .collect();
        steps.join("/")
    }
}

/// Whether an open menu shows `item`. A menu too long for its display
/// scrolls, and an item scrolled away has a frame past the menu's.
pub fn shows_item(menu: Rect, item: Rect) -> bool {
    const SLACK: f64 = 2.0;
    item.width > 0.0
        && item.height > 0.0
        && item.x >= menu.x - SLACK
        && item.y >= menu.y - SLACK
        && item.max_x() <= menu.max_x() + SLACK
        && item.max_y() <= menu.max_y() + SLACK
}

/// What to do at one accessibility role while walking up from a hit-tested
/// element inside an open pop-up menu (#205, #207).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuWalkStep {
    Press,
    Stop,
    Up,
}

/// Decide how the ancestor walk treats `role`. Stops at the enclosing menu
/// container so a click on a submenu's padding never walks into the parent
/// menu item.
pub fn menu_item_walk_step(role: Option<&str>) -> MenuWalkStep {
    match role {
        Some("AXMenuItem") => MenuWalkStep::Press,
        Some("AXMenu" | "AXMenuBar") => MenuWalkStep::Stop,
        _ => MenuWalkStep::Up,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EDIT_UNFOCUSED: [&str; 9] = [
        "Undo",
        "Redo",
        "",
        "Cut",
        "Copy",
        "Paste",
        "Select All",
        "",
        "Emoji & Symbols",
    ];
    const EDIT_FOCUSED: [&str; 10] = [
        "Undo",
        "Redo",
        "",
        "Cut",
        "Copy",
        "Copy As",
        "Paste",
        "Paste Over Selection",
        "",
        "Select All",
    ];

    fn menu(titles: &[&str]) -> Vec<String> {
        titles.iter().map(ToString::to_string).collect()
    }

    fn step(titles: &[&str], index: usize) -> MenuStep {
        MenuStep::new(menu(titles), index).expect("a titled item")
    }

    #[test]
    fn paste_is_found_after_copy_as_appears_before_it() {
        let paste = step(&EDIT_UNFOCUSED, 5);
        assert_eq!(paste.find(&menu(&EDIT_FOCUSED)), Ok(6));
    }

    #[test]
    fn a_moved_menu_bar_title_is_found_by_its_title() {
        let edit = step(&["Apple", "Figma", "File", "Edit", "Window"], 3);
        let live = menu(&["Apple", "Figma", "File", "View", "Edit", "Object"]);
        assert_eq!(edit.find(&live), Ok(4));
        let export = step(&["Open", "Export"], 1);
        assert_eq!(export.find(&menu(&["Open", "", "Save", "Export"])), Ok(3));
    }

    #[test]
    fn a_removed_or_renamed_item_is_gone() {
        let paste = step(&EDIT_UNFOCUSED, 5);
        assert_eq!(paste.find(&menu(&["Undo", "Redo"])), Err(Miss::Gone));
        assert_eq!(paste.find(&[]), Err(Miss::Gone));
        for renamed in ["paste", "Paste…", "Paste ", "Paste Here"] {
            let live = menu(&["Undo", "Redo", "", "Cut", "Copy", renamed]);
            assert_eq!(paste.find(&live), Err(Miss::Gone), "{renamed:?}");
        }
    }

    #[test]
    fn a_twin_counts_only_in_the_same_menu() {
        let twins = ["notes.txt", "todo.txt", "notes.txt"];
        let second = step(&twins, 2);
        assert_eq!(second.find(&menu(&twins)), Ok(2));
        assert_eq!(step(&twins, 0).find(&menu(&twins)), Ok(0));
        let grown = menu(&["new.txt", "notes.txt", "todo.txt", "notes.txt"]);
        assert_eq!(second.find(&grown), Err(Miss::Ambiguous));
        let vanished = menu(&["notes.txt", "todo.txt"]);
        assert_eq!(second.find(&vanished), Err(Miss::Ambiguous));
        assert_eq!(second.find(&menu(&["todo.txt"])), Err(Miss::Gone));
        let only = step(&["notes.txt", "todo.txt"], 0);
        assert_eq!(only.find(&menu(&twins)), Err(Miss::Ambiguous));
    }

    #[test]
    fn a_step_names_a_titled_item() {
        assert_eq!(MenuStep::new(menu(&["Undo", "", "Cut"]), 1), None);
        assert_eq!(MenuStep::new(menu(&["Undo"]), 1), None);
        assert_eq!(MenuStep::new(Vec::new(), 0), None);
        assert_eq!(step(&["Undo", "", "Cut"], 2).title(), "Cut");
    }

    fn path(steps: &[(&[&str], usize)]) -> MenuPath {
        let steps = steps.iter().map(|(titles, i)| step(titles, *i)).collect();
        MenuPath::new(false, steps).expect("a title and an item")
    }

    #[test]
    fn a_path_needs_a_title_and_an_item() {
        assert_eq!(MenuPath::new(false, Vec::new()), None);
        assert_eq!(MenuPath::new(false, vec![step(&["Edit"], 0)]), None);
        let paste = path(&[(&["File", "Edit"], 1), (&EDIT_UNFOCUSED, 5)]);
        assert_eq!(paste.titles(), ["Edit", "Paste"]);
        assert_eq!(paste.label(), "Edit > Paste");
        assert!(!paste.is_apple_menu());
    }

    #[test]
    fn the_token_outlives_a_rebuild_around_the_item() {
        let unfocused = path(&[(&["File", "Edit"], 1), (&EDIT_UNFOCUSED, 5)]);
        let focused = path(&[(&["File", "View", "Edit"], 2), (&EDIT_FOCUSED, 6)]);
        assert_eq!(unfocused.token(), focused.token());
        assert_ne!(
            focused.token(),
            path(&[(&["Edit"], 0), (&EDIT_FOCUSED, 5)]).token()
        );
    }

    #[test]
    fn the_token_tells_twins_and_slashes_apart() {
        let twins = ["notes.txt", "todo.txt", "notes.txt"];
        let nth = |i| path(&[(&["File"], 0), (&twins, i)]).token();
        assert_ne!(nth(0), nth(2));
        assert_eq!(nth(2), nth(2));
        let slashed = path(&[(&["File"], 0), (&["A/B", "A"], 0)]);
        let nested = path(&[(&["File"], 0), (&["A"], 0), (&["B"], 0)]);
        assert_ne!(slashed.token(), nested.token());
        let quoted = path(&[(&["File"], 0), (&["A\"/\"B"], 0)]);
        assert_ne!(quoted.token(), nested.token());
    }

    #[test]
    fn a_twin_listed_after_its_menu_changed_is_a_new_request() {
        let token = |titles: &[&str], i| path(&[(&["File"], 0), (titles, i)]).token();
        let old = ["notes.txt", "todo.txt", "notes.txt"];
        let new = ["new.txt", "notes.txt", "todo.txt", "notes.txt"];
        assert_eq!(step(&old, 2).find(&menu(&new)), Err(Miss::Ambiguous));
        assert_ne!(token(&old, 2), token(&new, 3));
        assert!(!token(&old, 2).contains("todo"));
        assert_eq!(token(&old, 1), token(&new, 2));
    }

    #[test]
    fn an_item_scrolled_out_of_its_menu_is_not_shown() {
        let menu = Rect::new(3240.0, 24.0, 200.0, 300.0);
        let row = |y| Rect::new(3240.0, y, 200.0, 22.0);
        assert!(shows_item(menu, row(29.0)));
        assert!(shows_item(menu, row(302.0)));
        assert!(!shows_item(menu, row(340.0)));
        assert!(!shows_item(menu, row(10.0)));
        assert!(!shows_item(menu, Rect::new(3240.0, 29.0, 0.0, 0.0)));
    }

    fn press(electron: bool, editing: bool, real_input: Option<bool>) -> Press {
        Press {
            in_menu_bar: true,
            apple_menu: false,
            electron,
            enabled: true,
            editing,
            real_input,
        }
    }

    #[test]
    fn an_electron_item_is_clicked_for_real_only_while_a_field_has_focus() {
        assert_eq!(press(true, false, None).route(), Route::Press);
        assert_eq!(press(true, true, None).route(), Route::RealClick);
    }

    #[test]
    fn real_input_forces_either_way() {
        assert_eq!(press(true, false, Some(true)).route(), Route::RealClick);
        assert_eq!(press(true, true, Some(false)).route(), Route::Press);
    }

    #[test]
    fn real_input_leaves_a_greyed_item_to_the_open_menu() {
        let greyed = |real_input| Press {
            enabled: false,
            ..press(true, true, real_input)
        };
        assert_eq!(greyed(Some(true)).route(), Route::RealClick);
        assert_eq!(greyed(None).route(), Route::Press);
        assert_eq!(greyed(Some(false)).route(), Route::Press);
    }

    #[test]
    fn other_apps_context_menus_and_the_apple_menu_keep_accessibility() {
        assert_eq!(press(false, true, Some(true)).route(), Route::Press);
        let context = Press {
            in_menu_bar: false,
            ..press(true, true, Some(true))
        };
        assert_eq!(context.route(), Route::Press);
        let apple = Press {
            apple_menu: true,
            ..press(true, true, Some(true))
        };
        assert_eq!(apple.route(), Route::Press);
    }

    #[test]
    fn a_title_on_another_screen_moves_to_the_same_offset_on_the_display() {
        let main = Rect::new(0.0, 0.0, 1512.0, 982.0);
        let display = Rect::new(3000.0, -1200.0, 1100.0, 700.0);
        let go = Rect::new(240.0, 0.0, 30.0, 24.0);
        assert_eq!(title_point(go, main, display), Some((3255.0, -1188.0)));
        let here = go.offset(3000.0, -1200.0);
        assert_eq!(title_point(here, display, display), Some((3255.0, -1188.0)));
    }

    #[test]
    fn a_title_past_the_display_or_below_its_menu_bar_has_no_point() {
        let main = Rect::new(0.0, 0.0, 3000.0, 982.0);
        let display = Rect::new(3000.0, 0.0, 800.0, 600.0);
        assert_eq!(
            title_point(Rect::new(1200.0, 0.0, 40.0, 24.0), main, display),
            None
        );
        assert_eq!(
            title_point(Rect::new(100.0, 300.0, 40.0, 24.0), main, display),
            None
        );
    }

    #[test]
    fn a_menu_counts_as_on_the_display_only_inside_it() {
        let display = Rect::new(3000.0, 0.0, 800.0, 600.0);
        assert!(on_display(Rect::new(3240.0, 24.0, 200.0, 300.0), display));
        assert!(!on_display(Rect::new(240.0, 24.0, 200.0, 300.0), display));
        assert!(!on_display(Rect::new(3700.0, 24.0, 200.0, 300.0), display));
        assert!(!on_display(Rect::new(3240.0, 24.0, 0.0, 0.0), display));
    }

    #[test]
    fn a_closed_electron_submenu_is_not_open_on_the_display() {
        // What a closed submenu of an Electron app reports: 10×10 at the
        // main screen's bottom left (#39).
        let display = Rect::new(8288.0, -700.0, 1100.0, 700.0);
        let closed = Rect::new(0.0, 1117.0, 10.0, 10.0);
        assert!(!on_display(closed, display));
        assert!(!is_open(closed));
        assert!(!is_open(Rect::new(0.0, 1117.0, 0.0, 0.0)));
        assert!(is_open(Rect::new(240.0, 24.0, 200.0, 28.0)));
    }

    const DISPLAY: Rect = Rect::new(3000.0, 0.0, 800.0, 600.0);
    const HERE: (&str, Rect) = ("here", Rect::new(3240.0, 24.0, 200.0, 300.0));
    const USERS: (&str, Rect) = ("the user's", Rect::new(240.0, 24.0, 200.0, 300.0));

    fn look(open: &[(&'static str, Rect)], unread: bool) -> OpenMenus<(&'static str, Rect)> {
        OpenMenus {
            open: open.to_vec(),
            unread,
        }
    }

    #[test]
    fn a_menu_the_app_does_not_answer_for_is_not_closed() {
        let on = |open: &[_], unread| match look(open, unread).on(DISPLAY) {
            MenuState::Open(menu) => MenuState::Open(*menu),
            MenuState::Closed => MenuState::Closed,
            MenuState::Unknown => MenuState::Unknown,
        };
        assert_eq!(on(&[], false), MenuState::Closed);
        assert_eq!(on(&[], true), MenuState::Unknown);
        assert_eq!(on(&[HERE], true), MenuState::Open("here"));
        assert_eq!(on(&[USERS, HERE], false), MenuState::Open("here"));
    }

    #[test]
    fn the_users_open_menu_is_off_the_display_and_never_the_loans() {
        assert_eq!(look(&[USERS], false).on(DISPLAY), MenuState::Closed);
        let off = |open: &[_], unread| look(open, unread).off(DISPLAY);
        assert_eq!(off(&[USERS], false), MenuState::Open(()));
        assert_eq!(off(&[HERE, USERS], true), MenuState::Open(()));
        assert_eq!(off(&[HERE], false), MenuState::Closed);
        assert_eq!(off(&[], false), MenuState::Closed);
    }

    #[test]
    fn a_menu_bar_read_in_part_never_rules_out_the_users_menu() {
        assert_eq!(look(&[], true).off(DISPLAY), MenuState::Unknown);
        assert_eq!(look(&[HERE], true).off(DISPLAY), MenuState::Unknown);
    }

    #[test]
    fn a_button_is_let_go_off_every_menu_or_nowhere() {
        let submenu = Rect::new(3440.0, 40.0, 200.0, 500.0);
        let menus = [HERE.1, submenu];
        let at = point_off_menus(DISPLAY, &menus).expect("room beside the menus");
        assert!(DISPLAY.contains(at) && !covered(&menus, at), "{at:?}");
        let first = point_off_menus(DISPLAY, &[]).expect("an empty display");
        let over_first = Rect::new(first.0 - 5.0, first.1 - 5.0, 10.0, 10.0);
        let next = point_off_menus(DISPLAY, &[over_first]).expect("room elsewhere");
        assert!(!over_first.contains(next));
        assert_eq!(point_off_menus(DISPLAY, &[DISPLAY]), None);
        let moved = DISPLAY.offset(-9000.0, 700.0);
        let at = point_off_menus(moved, &menus).expect("the display where it is now");
        assert!(moved.contains(at) && !DISPLAY.contains(at), "{at:?}");
        assert_eq!(point_off_menus(Rect::new(0.0, 0.0, 0.0, 0.0), &[]), None);
    }

    #[test]
    fn menu_item_walk_stops_at_menu_container_and_presses_menu_item() {
        assert_eq!(menu_item_walk_step(Some("AXMenuItem")), MenuWalkStep::Press);
        assert_eq!(menu_item_walk_step(Some("AXStaticText")), MenuWalkStep::Up);
        assert_eq!(menu_item_walk_step(Some("AXImage")), MenuWalkStep::Up);
        assert_eq!(menu_item_walk_step(Some("AXMenu")), MenuWalkStep::Stop);
        assert_eq!(menu_item_walk_step(Some("AXMenuBar")), MenuWalkStep::Stop);
    }
}
