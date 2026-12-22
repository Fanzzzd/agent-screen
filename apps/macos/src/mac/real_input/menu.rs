use super::come_forward;
use super::gestures::{Abort, Checks, check_front, click};
use super::{Outcome, Poster, begin_poster};
use crate::mac::ax::{self, MenuLookupError};
use crate::mac::cg;
use crate::model::{Rect, WindowTarget};
use agent_screen_model::menu_press::{self, MenuPath, MenuStep, Miss};
use objc2_core_graphics::{CGEventFlags, CGEventType};
use std::cell::Cell;
use std::thread;
use std::time::{Duration, Instant};

/// Half the points per move of the pointer's glide to a menu: small enough
/// for menu tracking to follow it.
const STEP: f64 = 4.0;

/// How long the menu bar gets to show the title, and a menu to open with
/// its item.
const MENU_OPENS: Duration = Duration::from_millis(1000);

/// How long the screen gets to show the item under the pointer.
const ITEM_SHOWS: Duration = Duration::from_millis(200);

/// How long a menu gets to go away after `AXCancel`.
const MENU_CLOSES: Duration = Duration::from_millis(300);

const UNANSWERED: &str = "the app did not answer Accessibility while reading its menu bar";
const TITLE_HIDDEN: &str = "the Agent Display's menu bar didn't show the app's menus, as when Displays have separate Spaces is off";

/// The frame of an open menu. A closed one reports none, or no size.
fn open_frame(menu: &ax::Element) -> Option<Rect> {
    ax::frame(menu).filter(|f| f.width > 0.0 && f.height > 0.0)
}

/// The frame of a menu open on the Agent Display. A closed submenu of an
/// Electron app reports a 10×10 frame at the main screen's bottom left,
/// so a size alone doesn't say it opened (#39).
fn open_on(menu: &ax::Element, area: Rect) -> Option<Rect> {
    open_frame(menu).filter(|f| menu_press::on_display(*f, area))
}

fn open_anywhere(menu: &ax::Element) -> bool {
    open_frame(menu).is_some_and(|f| {
        cg::active_displays()
            .into_iter()
            .any(|d| menu_press::on_display(f, cg::display_bounds(d)))
    })
}

/// The menu of `pid`'s menu bar that is open on the Agent Display.
fn menu_open_on(pid: i32, area: Rect) -> Option<ax::Element> {
    let bar = ax::menu_bar(pid).ok()?;
    ax::elements_attribute(&bar, "AXChildren")
        .iter()
        .filter_map(|title| ax::submenu(title).ok().flatten())
        .find(|menu| open_on(menu, area).is_some())
}

/// `title`'s menu, open on another display than the agent's.
fn menu_open_elsewhere(pid: i32, title: &MenuStep) -> Option<ax::Element> {
    let bar = ax::menu_bar(pid).ok()?;
    let title = ax::menu_child(&bar, title).ok()?.element;
    ax::submenu(&title).ok()?.filter(open_anywhere)
}

/// Close whatever the loan opened, with accessibility: never a key.
fn close_menu(pid: i32, area: Rect, title: &MenuStep) {
    let Some(menu) = menu_open_on(pid, area).or_else(|| menu_open_elsewhere(pid, title)) else {
        return;
    };
    let cancel = objc2_core_foundation::CFString::from_static_str("AXCancel");
    // The loan holds the process's input gate, so this skips it.
    // SAFETY: `menu` is a live AXUIElement, and `cancel` is a live CFString borrowed for the call.
    let error = unsafe { menu.perform_action(&cancel) };
    let asked = Instant::now();
    while menu_open_on(pid, area).is_some() {
        if asked.elapsed() > MENU_CLOSES {
            tracing::warn!("input queue: a menu is still open after AXCancel ({error:?})");
            return;
        }
        thread::sleep(Duration::from_millis(20));
    }
    tracing::info!("input queue: closed the menu with AXCancel ({error:?})");
}

/// Where the Agent Display's menu bar shows `title`, read from where
/// accessibility places it on its own screen.
fn title_on_display(title: &ax::Element, area: Rect) -> Option<(f64, f64)> {
    let frame = ax::frame(title)?;
    let screen = cg::active_displays()
        .into_iter()
        .map(cg::display_bounds)
        .find(|b| b.contains(frame.mid()))?;
    menu_press::title_point(frame, screen, area)
}

/// Whether `pid`'s menu bar title `name` is what the screen shows at `at`.
fn title_there(pid: i32, name: &str, at: (f64, f64)) -> bool {
    let seen = ax::on_screen_at(at);
    let ok = seen.as_ref().is_some_and(|(owner, element)| {
        *owner == pid
            && ax::string_attribute(element, "AXRole").as_deref() == Some("AXMenuBarItem")
            && ax::string_attribute(element, "AXTitle").as_deref() == Some(name)
    });
    if !ok {
        tracing::debug!(
            "input queue: at {at:?} the screen shows pid {:?}, {:?}",
            seen.as_ref().map(|(owner, _)| owner),
            seen.as_ref()
                .and_then(|(_, e)| ax::string_attribute(e, "AXRole")),
        );
    }
    ok
}

/// Why the live menus can't take the next step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lost {
    Unanswered,
    Missed {
        depth: usize,
        miss: Miss,
        siblings: usize,
    },
    NotOpen {
        elsewhere: bool,
    },
    OffDisplay,
    ScrolledAway,
}

impl From<MenuLookupError> for Lost {
    fn from(error: MenuLookupError) -> Self {
        match error {
            MenuLookupError::Unanswered => Self::Unanswered,
            MenuLookupError::Missed { miss, siblings } => Self::Missed {
                depth: 0,
                miss,
                siblings,
            },
        }
    }
}

/// The item of one step, read from the live open menu.
struct Spot {
    frame: Rect,
    enabled: bool,
}

/// Reads the path afresh from the app's menu bar at every use: the app may
/// replace its menus whenever it takes focus or opens one, and an element
/// kept from before then answers for a menu no longer on screen.
struct Picker<'a> {
    pid: i32,
    area: Rect,
    path: &'a MenuPath,
    poster: &'a Poster<'a>,
    allowed: &'a dyn Fn((f64, f64)) -> Result<(), &'static str>,
    /// The depths whose move is logged, as bits.
    moved: Cell<u32>,
}

impl Picker<'_> {
    fn child(&self, parent: &ax::Element, depth: usize) -> Result<ax::Element, Lost> {
        let step = &self.path.steps()[depth];
        let found = ax::menu_child(parent, step).map_err(|error| match error.into() {
            Lost::Missed { miss, siblings, .. } => Lost::Missed {
                depth,
                miss,
                siblings,
            },
            other => other,
        })?;
        let bit = 1 << depth;
        if found.index != step.index() && self.moved.get() & bit == 0 {
            self.moved.set(self.moved.get() | bit);
            tracing::info!(
                "input queue: menu item {:?} at depth {depth} moved from {} to {} of {}",
                step.title(),
                step.index(),
                found.index,
                found.siblings
            );
        }
        Ok(found.element)
    }

    /// The open menu that holds the item at `depth`, and its frame.
    fn menu(&self, depth: usize) -> Result<(ax::Element, Rect), Lost> {
        let mut menu = ax::menu_bar(self.pid)?;
        for above in 0..depth {
            let opener = self.child(&menu, above)?;
            menu = ax::submenu(&opener)?.ok_or(Lost::NotOpen { elsewhere: false })?;
        }
        match open_on(&menu, self.area) {
            Some(frame) => Ok((menu, frame)),
            None => Err(Lost::NotOpen {
                elsewhere: open_anywhere(&menu),
            }),
        }
    }

    fn item(&self, depth: usize) -> Result<Spot, Lost> {
        let (menu, menu_frame) = self.menu(depth)?;
        let item = self.child(&menu, depth)?;
        let frame = ax::frame(&item).ok_or(Lost::Unanswered)?;
        if !menu_press::shows_item(menu_frame, frame) {
            return Err(Lost::ScrolledAway);
        }
        if !menu_press::on_display(frame, self.area) {
            return Err(Lost::OffDisplay);
        }
        Ok(Spot {
            frame,
            enabled: ax::menu_item_enabled(&item)?,
        })
    }

    /// Log why the pick stops, without the titles of other items, which
    /// can name the user's files.
    fn reason(&self, lost: Lost) -> &'static str {
        if let Lost::Missed {
            depth,
            miss,
            siblings,
        } = lost
        {
            let step = &self.path.steps()[depth];
            tracing::info!(
                "input queue: menu item {:?} at depth {depth}, listed at {}, is {miss:?} among {siblings}",
                step.title(),
                step.index()
            );
        } else {
            tracing::info!(
                "input queue: the menu can't be used on {:?}: {lost:?}",
                self.area
            );
        }
        match lost {
            Lost::Unanswered => UNANSWERED,
            Lost::Missed {
                miss: Miss::Gone, ..
            } => "the menu item is no longer in the app's menu bar; list the menu again",
            Lost::Missed {
                miss: Miss::Ambiguous,
                ..
            } => {
                "the app's menu changed and several of its items share the item's title; list the menu again"
            }
            Lost::NotOpen { elsewhere: true } => "the menu opened outside the Agent Display",
            Lost::NotOpen { elsewhere: false } => "the menu didn't open",
            Lost::OffDisplay => "the menu item is not on the Agent Display",
            Lost::ScrolledAway => "the menu item is scrolled out of sight in its menu",
        }
    }

    fn move_to(&self, at: (f64, f64)) -> Result<(), &'static str> {
        self.poster
            .post_gated(CGEventType::MouseMoved, at)
            .map_err(|err| err.reason("the mouse event could not be created"))
    }

    /// Put the pointer on the path's menu bar title once two looks in a row
    /// find it at the same point, and say whether its menu is open. The
    /// menu bar shows the app in front, may hide until the pointer reaches
    /// the top of the screen, and moves its titles when the app rebuilds it.
    fn wait_for_title(&self) -> Result<((f64, f64), bool), &'static str> {
        let name = self.path.steps()[0].title();
        let asked = Instant::now();
        let mut pointer = None;
        let mut seen = 0;
        loop {
            (self.allowed)(pointer.unwrap_or_else(|| self.area.mid()))?;
            let mut spot = ax::menu_bar(self.pid)
                .map_err(Lost::from)
                .and_then(|bar| self.child(&bar, 0))
                .map(|title| title_on_display(&title, self.area));
            if let Ok(Some(at)) = spot {
                if pointer != Some(at) {
                    (self.allowed)(at)?;
                    self.move_to(at)?;
                    pointer = Some(at);
                    seen = 0;
                }
                seen = if title_there(self.pid, name, at) {
                    seen + 1
                } else {
                    0
                };
                if seen == 2 {
                    let open = match self.menu(1) {
                        Ok(_) => Some(true),
                        Err(Lost::NotOpen { .. }) => Some(false),
                        Err(lost) => {
                            spot = Err(lost);
                            seen = 0;
                            None
                        }
                    };
                    if let Some(open) = open {
                        tracing::info!(
                            "input queue: menu bar title on the display at {at:?}, open: {open}"
                        );
                        return Ok((at, open));
                    }
                }
            } else {
                seen = 0;
            }
            if asked.elapsed() > MENU_OPENS {
                return Err(match spot {
                    Err(lost) => self.reason(lost),
                    Ok(None) => "the menu bar title has no place on the Agent Display's menu bar",
                    Ok(Some(_)) => TITLE_HIDDEN,
                });
            }
            thread::sleep(Duration::from_millis(30));
        }
    }

    /// The item at `depth`, once its menu is open and shows it.
    fn wait_for_item(&self, depth: usize, pointer: (f64, f64)) -> Result<Spot, &'static str> {
        let asked = Instant::now();
        loop {
            (self.allowed)(pointer)?;
            match self.item(depth) {
                Ok(spot) => return Ok(spot),
                Err(lost) if asked.elapsed() > MENU_OPENS => return Err(self.reason(lost)),
                Err(_) => thread::sleep(Duration::from_millis(20)),
            }
        }
    }

    /// Why the pick stops once the item's menu had been open.
    fn reason_after_open(&self, lost: Lost) -> &'static str {
        match lost {
            Lost::NotOpen { .. } => "the menu closed",
            lost => self.reason(lost),
        }
    }

    /// Whether the pointer at `at` still rests on the item at `depth`, and
    /// the item can be chosen.
    fn on_item(&self, depth: usize, at: (f64, f64)) -> Result<(), &'static str> {
        let spot = self
            .item(depth)
            .map_err(|lost| self.reason_after_open(lost))?;
        if !spot.frame.contains(at) {
            return Err("the menu item moved as the pointer reached it");
        }
        if !spot.enabled {
            return Err("the menu item is disabled");
        }
        Ok(())
    }

    fn wait_for_item_under(&self, depth: usize, at: (f64, f64)) -> Result<(), &'static str> {
        let title = self.path.steps()[depth].title();
        let asked = Instant::now();
        while !ax::menu_item_shown_at(self.pid, at, title) {
            (self.allowed)(at)?;
            if asked.elapsed() > ITEM_SHOWS {
                return Err("the screen shows something else where the menu item is");
            }
            thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    }

    /// Glide to the item at `depth`. Into a submenu the pointer moves
    /// across first, so it doesn't cross its menu's other items, which
    /// would close the submenu.
    fn glide_to(&self, depth: usize, from: (f64, f64), to: (f64, f64)) -> Result<(), &'static str> {
        let corner = if depth == 1 {
            (from.0, to.1)
        } else {
            (to.0, from.1)
        };
        for (from, to) in [(from, corner), (corner, to)] {
            glide(self.poster, from, to, |at| {
                (self.allowed)(at)?;
                self.menu(depth)
                    .map_err(|lost| self.reason_after_open(lost))?;
                (self.allowed)(at)
            })?;
        }
        Ok(())
    }

    /// From the title at `at`, whose menu is open, go down to the path's
    /// last item and choose it with `press`.
    fn choose(
        &self,
        at: (f64, f64),
        press: impl Fn((f64, f64)) -> Result<(), &'static str>,
    ) -> Result<(), &'static str> {
        let last = self.path.steps().len() - 1;
        let mut pointer = at;
        for depth in 1..=last {
            let to = self.wait_for_item(depth, pointer)?.frame.mid();
            self.glide_to(depth, pointer, to)?;
            pointer = to;
            self.on_item(depth, to)?;
        }
        self.wait_for_item_under(last, pointer)?;
        self.on_item(last, pointer)?;
        press(pointer)?;
        // The chosen item blinks before its menu goes away.
        let clicked = Instant::now();
        while menu_open_on(self.pid, self.area).is_some() {
            if clicked.elapsed() > MENU_OPENS {
                return Err("the menu stayed open after the click, so the item didn't take it");
            }
            thread::sleep(Duration::from_millis(30));
        }
        Ok(())
    }
}

/// Choose an item of `target`'s app's menu bar with the user's pointer: a
/// real click on the title on the Agent Display's own menu bar, then on
/// the item in the menu that opens there. Electron then sees a mouse
/// event, not a shortcut (#39). The target is checked before every event,
/// with the user's touch, the app still in front and the menu still open.
/// No key is ever sent; a menu left open on any stop closes with
/// `AXCancel`. `Stopped` means a button went down, `Refused` that none did.
/// A press that has to stop while its button is down closes the menu
/// first, so the release picks nothing, then goes up where
/// `find_safe_release` says, never over Agent Screen's own windows or a
/// Protected App; with no such point it goes to the app alone, when
/// `can_post_to_target` allows.
pub(crate) fn pick_menu_item(
    target: WindowTarget,
    area: Rect,
    path: &MenuPath,
    gate: crate::mac::armed_hold::LoanGate<'_>,
    guards: &Checks<
        impl Fn() -> Result<(), &'static str>,
        impl Fn((f64, f64)) -> Option<&'static str>,
    >,
    find_safe_release: impl Fn((f64, f64)) -> Option<(f64, f64)>,
    can_post_to_target: impl Fn() -> bool,
) -> Outcome {
    let (_session, poster) = match begin_poster(Some(target.pid), CGEventFlags(0), gate) {
        Ok(v) => v,
        Err(out) => return out,
    };
    let pid = target.pid;
    let check = |at| guards.target_ok(at);
    let target_ok = || check(area.mid());
    if let Err(why) =
        target_ok().and_then(|()| come_forward(target, || guards.loan_ok(), target_ok))
    {
        return Outcome::Refused(why);
    }
    let allowed = |at| check(at).and_then(|()| check_front(pid));
    let picker = Picker {
        pid,
        area,
        path,
        poster: &poster,
        allowed: &allowed,
        moved: Cell::new(0),
    };
    let (title, open) = match picker.wait_for_title() {
        Ok(found) => found,
        Err(why) => return Outcome::Refused(why),
    };
    let close = || close_menu(pid, area, &path.steps()[0]);
    let abort = Abort {
        pid,
        close: &close,
        find_safe_release: &find_safe_release,
        can_post_to_target: &can_post_to_target,
    };
    let pressed = Cell::new(false);
    let press = |at| match click(&poster, at, &allowed, &abort) {
        Ok(()) => {
            pressed.set(true);
            Ok(())
        }
        Err(halt) => {
            pressed.set(pressed.get() || halt.pressed);
            Err(halt.why)
        }
    };
    // A click on the title of an open menu closes it.
    let opened = if open { Ok(()) } else { press(title) };
    match opened.and_then(|()| picker.choose(title, press)) {
        Ok(()) => Outcome::Done,
        Err(why) => {
            close();
            Outcome::fail(pressed.get(), why)
        }
    }
}

/// Move the pointer from `from` to `to` in small steps, checking `ok`
/// before each.
fn glide(
    poster: &Poster<'_>,
    from: (f64, f64),
    to: (f64, f64),
    ok: impl Fn((f64, f64)) -> Result<(), &'static str>,
) -> Result<(), &'static str> {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    let steps = super::step_count(dx.hypot(dy), STEP * 2.0, 1, 200);
    for i in 1..=steps {
        let t = f64::from(i) / f64::from(steps);
        let at = (from.0 + dx * t, from.1 + dy * t);
        ok(at)?;
        if let Err(err) = poster.post_gated(CGEventType::MouseMoved, at) {
            return Err(err.reason("a mouse event could not be created"));
        }
        thread::sleep(Duration::from_millis(8));
    }
    thread::sleep(Duration::from_millis(60));
    Ok(())
}
