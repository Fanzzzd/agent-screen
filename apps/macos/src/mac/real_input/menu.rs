use super::come_forward;
use super::gestures::{Abort, Checks, check_front, click};
use super::{Outcome, Poster, begin_poster};
use crate::mac::ax::{self, MenuLookupError};
use crate::mac::{cg, popups};
use crate::model::{Rect, WindowTarget};
use agent_screen_model::menu_press::{self, MenuPath, MenuState, Miss};
use agent_screen_model::open_menu::MENU_LAYER;
use agent_screen_model::real_drag::Held;
use objc2_application_services::AXError;
use objc2_core_graphics::{CGEventFlags, CGEventType};
use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};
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

/// How long the app gets to say which menu is open, and the menu to go
/// away after `AXCancel`.
const MENU_CLOSES: Duration = Duration::from_millis(300);

const UNANSWERED: &str = "the app did not answer Accessibility while reading its menu bar";
const OPEN_ELSEWHERE: &str = "the app has a menu open outside the Agent Display, perhaps the user's, and a click would close it; wait until it closes";
const TITLE_HIDDEN: &str = "the Agent Display's menu bar didn't show the app's menus, as when Displays have separate Spaces is off";

/// Test hook (`debugMenuWait`): how long the next pick waits, once its app
/// is in front, for a script to open a menu on the Agent Display, in
/// milliseconds.
static OPEN_MENU_WAIT_MS: AtomicU64 = AtomicU64::new(0);

pub(crate) fn set_menu_wait_for_tests(ms: u64) {
    OPEN_MENU_WAIT_MS.store(ms, Ordering::Relaxed);
}

fn wait_for_open_menu_in_tests(pid: i32, area: Rect) {
    let wait = Duration::from_millis(OPEN_MENU_WAIT_MS.swap(0, Ordering::Relaxed));
    let asked = Instant::now();
    while asked.elapsed() < wait && !matches!(ax::open_menus(pid).on(area), MenuState::Open(_)) {
        thread::sleep(Duration::from_millis(10));
    }
}

/// Refuse while `pid` has a menu open off the Agent Display, or doesn't
/// say that it has none: coming forward would close it.
fn no_menu_elsewhere(pid: i32, area: Rect) -> Result<(), &'static str> {
    let asked = Instant::now();
    loop {
        match ax::open_menus(pid).off(area) {
            MenuState::Closed => return Ok(()),
            MenuState::Open(()) => return Err(OPEN_ELSEWHERE),
            MenuState::Unknown if asked.elapsed() > MENU_CLOSES => return Err(UNANSWERED),
            MenuState::Unknown => thread::sleep(Duration::from_millis(20)),
        }
    }
}

/// Close the menu of `pid`'s menu bar open on the Agent Display, with
/// accessibility: never a key. A menu on another display is the user's
/// and stays open, so each try looks at where the Agent Display is then,
/// and none is made once it is gone. Whether the app confirms that no menu
/// is open there now.
fn close_menu(pid: i32, area_now: &dyn Fn() -> Option<Rect>) -> bool {
    let mut asked = Instant::now();
    let mut cancelled = None;
    loop {
        let Some(area) = area_now() else {
            tracing::info!("input queue: no menu to close, the Agent Display is gone");
            return false;
        };
        let menus = ax::open_menus(pid);
        // The look can take a while: it says nothing of a display that
        // moved or went away meanwhile.
        let still_there = area_now() == Some(area);
        match menus.on(area) {
            MenuState::Closed if still_there => {
                if let Some(error) = cancelled {
                    tracing::info!("input queue: closed the menu with AXCancel ({error:?})");
                }
                return true;
            }
            MenuState::Unknown if !crate::mac::app::is_pid_running(pid) => return true,
            MenuState::Open(menu) if still_there && cancelled != Some(AXError::Success) => {
                if cancelled.is_none() {
                    asked = Instant::now();
                }
                let cancel = objc2_core_foundation::CFString::from_static_str("AXCancel");
                // The loan holds the process's input gate, so this skips it.
                // SAFETY: `menu` is a live AXUIElement, and `cancel` is a live CFString borrowed for the call.
                cancelled = Some(unsafe { menu.perform_action(&cancel) });
            }
            MenuState::Closed | MenuState::Open(_) | MenuState::Unknown => {}
        }
        if asked.elapsed() > MENU_CLOSES {
            tracing::warn!("input queue: a menu may still be open, after AXCancel {cancelled:?}");
            return false;
        }
        thread::sleep(Duration::from_millis(20));
    }
}

/// The menus of `pid` the window server shows, submenus too, whether the
/// app answers or not.
fn drawn_menus(pid: i32) -> impl Iterator<Item = Rect> {
    popups::before()
        .into_iter()
        .filter(move |w| w.pid == pid && w.layer == MENU_LAYER)
        .map(|w| w.bounds)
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

/// What a look at the title's menu settles: whether it is open on the
/// Agent Display, or why the pick stops. A click on the title would close
/// a menu open elsewhere. None when the look has to be repeated.
fn title_open(look: Result<(), Lost>) -> Option<Result<bool, &'static str>> {
    match look {
        Ok(()) => Some(Ok(true)),
        Err(Lost::NotOpen { elsewhere: false }) => Some(Ok(false)),
        Err(Lost::NotOpen { elsewhere: true }) => Some(Err(OPEN_ELSEWHERE)),
        Err(_) => None,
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
    /// Where the menu read last was open.
    menu_at: Cell<Option<Rect>>,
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
                "input queue: the menu item at depth {depth} moved from {} to {} of {}",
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
        match ax::menu_frame(&menu)?.filter(|frame| menu_press::is_open(*frame)) {
            Some(frame) if menu_press::on_display(frame, self.area) => {
                self.menu_at.set(Some(frame));
                Ok((menu, frame))
            }
            frame => Err(Lost::NotOpen {
                elsewhere: frame.is_some(),
            }),
        }
    }

    fn item(&self, depth: usize) -> Result<Spot, Lost> {
        let (menu, menu_frame) = self.menu(depth)?;
        let item = self.child(&menu, depth)?;
        let frame = ax::menu_frame(&item)?.ok_or(Lost::Unanswered)?;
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

    /// Log why the pick stops, without any title: they can name the user's
    /// files.
    fn reason(&self, lost: Lost) -> &'static str {
        if let Lost::Missed {
            depth,
            miss,
            siblings,
        } = lost
        {
            let step = &self.path.steps()[depth];
            tracing::info!(
                "input queue: the menu item at depth {depth}, listed at {}, is {miss:?} among {siblings}",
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
    /// The pointer moves only once every menu is known not to be open on
    /// another display, where a click would close the user's.
    fn wait_for_title(&self) -> Result<((f64, f64), bool), &'static str> {
        let name = self.path.steps()[0].title();
        let asked = Instant::now();
        let mut pointer = None;
        let mut seen = 0;
        loop {
            (self.allowed)(pointer.unwrap_or_else(|| self.area.mid()))?;
            let menus = ax::open_menus(self.pid);
            let mut spot = match menus.off(self.area) {
                MenuState::Open(()) => return Err(OPEN_ELSEWHERE),
                MenuState::Unknown => Err(Lost::Unanswered),
                MenuState::Closed => ax::menu_bar(self.pid)
                    .map_err(Lost::from)
                    .and_then(|bar| self.child(&bar, 0))
                    .map(|title| title_on_display(&title, self.area)),
            };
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
                    let look = self.menu(1).map(|_| ());
                    if let Some(open) = title_open(look) {
                        let open = open?;
                        tracing::info!(
                            "input queue: menu bar title on the display at {at:?}, open: {open}"
                        );
                        return Ok((at, open));
                    }
                    spot = look.map(|()| Some(at));
                    seen = 0;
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
    /// last item and choose it with `press`, which clicks at a point while
    /// the check it is given still finds the item there.
    fn choose(
        &self,
        at: (f64, f64),
        press: impl Fn((f64, f64), &dyn Fn() -> Result<(), &'static str>) -> Result<(), &'static str>,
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
        press(pointer, &|| self.on_item(last, pointer))?;
        self.wait_for_close()
    }

    /// The chosen item blinks before its menu goes away.
    fn wait_for_close(&self) -> Result<(), &'static str> {
        let clicked = Instant::now();
        loop {
            let still = match ax::open_menus(self.pid).on(self.area) {
                MenuState::Closed => return Ok(()),
                MenuState::Open(_) => {
                    "the menu stayed open after the click, so the item didn't take it"
                }
                // Choosing Quit ends the app that would answer.
                MenuState::Unknown if !crate::mac::app::is_pid_running(self.pid) => return Ok(()),
                MenuState::Unknown => {
                    "the item was clicked, but the app did not answer Accessibility afterwards, so whether the item took the click is not known"
                }
            };
            if clicked.elapsed() > MENU_OPENS {
                return Err(still);
            }
            thread::sleep(Duration::from_millis(30));
        }
    }
}

/// Choose an item of `target`'s app's menu bar with the user's pointer: a
/// real click on the title on the Agent Display's own menu bar, then on
/// the item in the menu that opens there. Electron then sees a mouse
/// event, not a shortcut (#39). The target is checked before every event,
/// with the user's touch, the app still in front and the menu still open.
/// No key is ever sent. Once this pressed a button, on the title or on an
/// item of a menu that was open already, any stop closes the menu on the
/// Agent Display with `AXCancel`; before that every menu stays as it was.
/// One open on another display refuses the pick, and so does an app that
/// doesn't say whether it has one. `Stopped` means a button went down,
/// `Refused` that none did.
/// A press that has to stop while its button is down closes the menu
/// first. The button then goes up where `find_safe_release` says, off the
/// menus it is given, which the app may not have closed, and never over
/// Agent Screen's own windows or a Protected App. With no such point it
/// goes to the app alone, when `can_post_to_target` allows, at a point off
/// those menus, or not at all. `area_now` gives the Agent Display's bounds,
/// None once it is gone: a stop looks at where the display is by then.
pub(crate) fn pick_menu_item(
    target: WindowTarget,
    area_now: impl Fn() -> Option<Rect>,
    path: &MenuPath,
    gate: crate::mac::armed_hold::LoanGate<'_>,
    guards: &Checks<
        impl Fn() -> Result<(), &'static str>,
        impl Fn((f64, f64)) -> Option<&'static str>,
    >,
    find_safe_release: impl Fn(Held, &[Rect]) -> Option<(f64, f64)>,
    can_post_to_target: impl Fn() -> bool,
) -> Outcome {
    let (_session, poster) = match begin_poster(Some(target.pid), CGEventFlags(0), gate) {
        Ok(v) => v,
        Err(out) => return out,
    };
    let pid = target.pid;
    let Some(area) = area_now() else {
        return Outcome::Refused("the Agent Display is gone");
    };
    let check = |at| guards.target_ok(at);
    let target_ok = || check(area.mid());
    if let Err(why) = target_ok()
        .and_then(|()| no_menu_elsewhere(pid, area))
        .and_then(|()| come_forward(target, || guards.loan_ok(), target_ok, || gate.live()))
    {
        return Outcome::Refused(why);
    }
    wait_for_open_menu_in_tests(pid, area);
    let allowed = |at| check(at).and_then(|()| check_front(pid));
    let picker = Picker {
        pid,
        area,
        path,
        poster: &poster,
        allowed: &allowed,
        moved: Cell::new(0),
        menu_at: Cell::new(None),
    };
    let (title, open) = match picker.wait_for_title() {
        Ok(found) => found,
        Err(why) => return Outcome::Refused(why),
    };
    let close = || {
        let closed = close_menu(pid, &area_now);
        let last_seen = picker.menu_at.get().filter(|_| !closed);
        drawn_menus(pid).chain(last_seen).collect()
    };
    let abort = Abort {
        pid,
        area_now: &area_now,
        close: &close,
        find_safe_release: &find_safe_release,
        can_post_to_target: &can_post_to_target,
    };
    let pressed = Cell::new(false);
    let press =
        |at, still_there: &dyn Fn() -> _| match click(&poster, at, still_there, &allowed, &abort) {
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
    let opened = if open {
        Ok(())
    } else {
        press(title, &|| Ok(()))
    };
    match opened.and_then(|()| picker.choose(title, press)) {
        Ok(()) => Outcome::Done,
        Err(why) => {
            if pressed.get() {
                close_menu(pid, &area_now);
            }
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

#[test]
fn a_menu_open_elsewhere_never_reads_as_closed() {
    let elsewhere = Lost::NotOpen { elsewhere: true };
    assert_eq!(title_open(Err(elsewhere)), Some(Err(OPEN_ELSEWHERE)));
    let closed = Lost::NotOpen { elsewhere: false };
    assert_eq!(title_open(Err(closed)), Some(Ok(false)));
    assert_eq!(title_open(Ok(())), Some(Ok(true)));
    assert_eq!(title_open(Err(Lost::Unanswered)), None);
}
