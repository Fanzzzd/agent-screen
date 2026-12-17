//! A launch of a running app keeps the user's front app (ADR 0001).
//! Asked for a window, through its New Window item, a reopen event or
//! `open -g` with a file, an app may activate itself as the window shows:
//! Finder does. It then stayed the active app, and the user's next keys
//! went to it. While the launch runs, and `TAIL` after, Agent Screen gives
//! the front back to the app the user had in front, unless the user
//! brought the launched app forward themselves.

#[cfg(not(test))]
use crate::prelude::*;
use core::time::Duration;

/// How long after a launch returns an activation of its app is still the
/// launch's: an app given a file may show its window, and activate, after
/// the launch stopped waiting for it.
pub const TAIL: Duration = Duration::from_secs(5);

/// How long the give-back waits for the user's app to come to the front
/// before it gives up.
pub const GIVE_BACK: Duration = Duration::from_millis(1_000);

/// After this long without the front, the give-back also activates the
/// user's app, as an Electron app that ignores the first request needs.
pub const ACTIVATE_AFTER: Duration = Duration::from_millis(200);

/// What a give-back of the front to `to` knows once `to` took hold
/// (`key_window_after_give_back`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyAfterGiveBack {
    /// The window server's front process now.
    pub front: i32,
    pub to: i32,
    /// The window `to` named as focused when the give-back began.
    pub before: Option<u32>,
    /// The window `to` names as focused now, read right before.
    pub now: Option<u32>,
    /// Whether `before` is on an Agent Display.
    pub on_agent_display: bool,
    /// Whether `to` is a browser's app shim (`is_browser_app_shim`).
    pub app_shim: bool,
}

/// Bundle id prefixes of the app shims Chromium browsers make for
/// installed web apps (PWAs).
pub const BROWSER_APP_SHIM_PREFIXES: &[&str] = &[
    "com.google.Chrome.app.",
    "com.microsoft.edgemac.app.",
    "com.brave.Browser.app.",
];

/// Whether a process, with executable name `executable` and bundle id
/// `bundle`, is a Chromium browser's app shim for a web app: its
/// executable is `app_mode_loader`, or its bundle id has a browser's
/// shim prefix. The make-key records go to none: `AutoRaise` reported that
/// this record family, copied from yabai, closed Chrome PWA windows
/// (flagged by review of #490). A missing key window is the lesser harm.
pub fn is_browser_app_shim(executable: Option<&str>, bundle: Option<&str>) -> bool {
    executable == Some("app_mode_loader")
        || bundle.is_some_and(|b| BROWSER_APP_SHIM_PREFIXES.iter().any(|p| b.starts_with(p)))
}

/// The window a give-back of the front makes key once it took hold.
/// Making `to` the front process with its window isn't enough after
/// another app activated itself: Cursor came back as the active app with
/// no key window, and every key the user typed went nowhere until they
/// clicked (the 10-agent benchmark, round r28, after Finder's Command-N,
/// Go to Folder and Find). None while another app is in front, as the
/// user's own switch stands; when `to` named no window; when its focused
/// window changed since, as after the user's click on another of its
/// windows or the window's close; for a window on an Agent Display,
/// which is the agent's; and for a browser's app shim.
pub fn key_window_after_give_back(k: KeyAfterGiveBack) -> Option<u32> {
    k.before
        .filter(|_| k.front == k.to && k.now == k.before && !k.on_agent_display && !k.app_shim)
}

/// The launches of running apps now guarded, one entry per launch: its
/// app, when it began, and when it ended, while it lasts and `TAIL` after.
#[derive(Clone, Debug)]
pub struct Guards<T> {
    held: Vec<(u64, i32, T, Option<T>)>,
    next: u64,
}

impl<T> Default for Guards<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Guards<T> {
    pub const fn new() -> Self {
        Self {
            held: Vec::new(),
            next: 0,
        }
    }
}

impl<T> Guards<T>
where
    T: Copy + Ord + core::ops::Add<Duration, Output = T>,
{
    /// Guard a launch of `pid` beginning at `now`. Returns the launch's id.
    pub fn begin(&mut self, pid: i32, now: T) -> u64 {
        self.held
            .retain(|&(_, _, _, ended)| ended.is_none_or(|e| e + TAIL > now));
        let id = self.next;
        self.next += 1;
        self.held.push((id, pid, now, None));
        id
    }

    /// The launch ended at `now`: its guard lasts `TAIL` more.
    pub fn end(&mut self, launch: u64, now: T) {
        if let Some(entry) = self.held.iter_mut().find(|(id, ..)| *id == launch) {
            entry.3 = Some(now);
        }
    }

    /// When the earliest launch of `pid` guarded at `now` began, if any.
    pub fn since(&self, pid: i32, now: T) -> Option<T> {
        self.held
            .iter()
            .filter(|&&(_, p, _, ended)| p == pid && ended.is_none_or(|e| e + TAIL > now))
            .map(|&(_, _, began, _)| began)
            .min()
    }
}

/// The app to give the front back to when `pid` came to the front after
/// `previous`, Agent Screen being `own`: `previous`, while a launch of
/// `pid` is `guarded`, unless Agent Screen itself brings `pid` forward
/// (`ours`, an Input Loan, a Keyboard Borrow or a front hold), or the user
/// did (`user_chose`). Never Agent Screen: an app over it, as after a click
/// in the Viewer, stays (#41).
pub fn give_back_to(
    previous: Option<i32>,
    pid: i32,
    own: i32,
    guarded: bool,
    ours: bool,
    user_chose: bool,
) -> Option<i32> {
    if !guarded || ours || user_chose {
        return None;
    }
    previous.filter(|&p| p != pid && p != own && p > 0)
}

/// How long after an app on an Agent Display made itself the front app a
/// give-back of the front to the app before it may still start or run.
/// Past it the user may have moved on, and the app before is stale: a
/// busy main thread once handed it over seconds late, and it activated
/// Finder over the window the user had clicked since.
pub const RETURN_FRONT_WITHIN: Duration = Duration::from_millis(2_000);

/// Whether a give-back of the front, from `pid`, which came to the front at
/// `activated_at`, to `previous`, the app before it, should stop at `now`,
/// with the window server's front process `front` (0 or less when it can't
/// say): past `RETURN_FRONT_WITHIN`, or once an app other than these two
/// came to the front since, as the user's click on their own window does.
/// What they did stands. `previous` in front is the give-back's own
/// `AXFrontmost` taking hold: an Electron app or Dia may still have to be
/// activated as well, as `launch_front::give_back` does.
pub fn return_front_stale<T>(activated_at: T, now: T, pid: i32, previous: i32, front: i32) -> bool
where
    T: Copy + Ord + core::ops::Add<Duration, Output = T>,
{
    now > activated_at + RETURN_FRONT_WITHIN || (front > 0 && front != pid && front != previous)
}

/// The app to give the front back to when an app on an Agent Display made
/// itself the front app after `previous`: never `previous` when it is an
/// agent's app too (`previous_agents`). In the benchmark Notes, which an
/// agent had started, got the front back that way and kept the user's
/// keys for minutes, through every click of theirs on their own window.
pub fn return_front_to(previous: i32, previous_agents: bool) -> Option<i32> {
    (!previous_agents).then_some(previous)
}

/// Faceless system processes that present a panel for a text field and
/// make themselves the active app as they do. An agent's click or focus
/// into a field of a background app makes it present one too, and it then
/// takes the user's keys for about a second.
///
/// - `com.apple.AutoFillPanelService`: autofill's suggestions for a field
///   that became first responder (the 10-agent benchmark, 2026-12-11).
pub const SYSTEM_PANELS: &[&str] = &["com.apple.AutoFillPanelService"];

/// How long after an agent's action ends a system panel's activation is
/// still the action's: autofill presents within a second or so of the
/// field's focus, later on a busy Mac. As long as a display counts as just
/// driven (`new_window::ACTION_WINDOW`).
pub const PANEL_AFTER_ACTION: Duration = Duration::from_secs(3);

/// Whether the app with bundle id `bundle` is a system panel
/// (`SYSTEM_PANELS`), or one of `extra`, as the e2e instance's stand-in.
pub fn is_system_panel(bundle: Option<&str>, extra: &[&str]) -> bool {
    bundle.is_some_and(|b| SYSTEM_PANELS.contains(&b) || extra.contains(&b))
}

/// When a system panel `pid` (`is_system_panel`) came to the front at `now`
/// after `previous`, Agent Screen being `own`, whether it was an agent's:
/// an agent acted on a display at `agent_at`, `PANEL_AFTER_ACTION` or less
/// before, and the user pressed nothing that moves the focus in that span
/// (`user_at`, their last click, Tab or Command shortcut outside Agent
/// Screen). Such a press may have focused a field of their own app, and
/// their autofill stays, whichever came first: `agent_at` is any agent's
/// last action on any display, so with several agents at work it is
/// nearly always recent, and an action just after the user's click says
/// nothing about whose field the panel is for. Their typing doesn't count:
/// in the benchmark the person typed into their editor all along, and
/// autofill presents on a field's focus.
/// Returns the app to give the front back to, as `give_back_to` does.
pub fn panel_give_back_to<T>(
    previous: Option<i32>,
    pid: i32,
    own: i32,
    agent_at: T,
    user_at: Option<T>,
    ours: bool,
    now: T,
) -> Option<i32>
where
    T: Copy + Ord + core::ops::Add<Duration, Output = T>,
{
    let agents = agent_at + PANEL_AFTER_ACTION >= now;
    let user_pressed = user_at.is_some_and(|u| u + PANEL_AFTER_ACTION >= now);
    give_back_to(previous, pid, own, agents, ours, user_pressed)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FINDER: i32 = 300;
    const CURSOR: i32 = 400;
    const OWN: i32 = 100;

    #[test]
    fn an_app_that_activates_itself_during_its_launch_gives_the_front_back() {
        assert_eq!(
            give_back_to(Some(CURSOR), FINDER, OWN, true, false, false),
            Some(CURSOR)
        );
    }

    #[test]
    fn the_user_bringing_the_app_forward_keeps_it_in_front() {
        assert_eq!(
            give_back_to(Some(CURSOR), FINDER, OWN, true, false, true),
            None
        );
    }

    #[test]
    fn agent_screen_bringing_it_forward_keeps_it() {
        assert_eq!(
            give_back_to(Some(CURSOR), FINDER, OWN, true, true, false),
            None
        );
    }

    #[test]
    fn no_guard_no_give_back() {
        assert_eq!(
            give_back_to(Some(CURSOR), FINDER, OWN, false, false, false),
            None
        );
    }

    #[test]
    fn never_to_agent_screen_the_app_itself_or_nothing() {
        assert_eq!(
            give_back_to(Some(OWN), FINDER, OWN, true, false, false),
            None
        );
        assert_eq!(
            give_back_to(Some(FINDER), FINDER, OWN, true, false, false),
            None
        );
        assert_eq!(give_back_to(None, FINDER, OWN, true, false, false), None);
        assert_eq!(give_back_to(Some(0), FINDER, OWN, true, false, false), None);
    }

    #[test]
    fn a_guard_lasts_while_the_launch_runs_and_its_tail() {
        let s = |n: u64| Duration::from_secs(n);
        let mut guards: Guards<Duration> = Guards::new();
        let id = guards.begin(FINDER, s(10));
        assert_eq!(guards.since(FINDER, s(100)), Some(s(10)), "while it runs");
        assert_eq!(guards.since(CURSOR, s(11)), None, "only its own app");
        guards.end(id, s(20));
        assert_eq!(guards.since(FINDER, s(24)), Some(s(10)), "in its tail");
        assert_eq!(guards.since(FINDER, s(25)), None, "after its tail");
    }

    #[test]
    fn two_launches_of_one_app_each_hold_their_own_guard() {
        let s = |n: u64| Duration::from_secs(n);
        let mut guards: Guards<Duration> = Guards::new();
        let first = guards.begin(FINDER, s(10));
        let second = guards.begin(FINDER, s(12));
        guards.end(first, s(13));
        assert_eq!(guards.since(FINDER, s(30)), Some(s(12)), "the second runs");
        guards.end(second, s(31));
        assert_eq!(guards.since(FINDER, s(35)), Some(s(12)));
        assert_eq!(guards.since(FINDER, s(36)), None);
        // Ended guards are dropped as the next begins.
        guards.begin(CURSOR, s(40));
        assert_eq!(guards.held.len(), 1);
    }

    const PANEL: i32 = 500;
    const STICKIES: i32 = 600;

    #[test]
    fn a_give_back_runs_while_the_app_is_still_in_front_and_fresh() {
        let ms = Duration::from_millis;
        assert!(!return_front_stale(
            ms(1_000),
            ms(1_100),
            FINDER,
            CURSOR,
            FINDER
        ));
        assert!(!return_front_stale(
            ms(1_000),
            ms(3_000),
            FINDER,
            CURSOR,
            FINDER
        ));
        // WindowServer couldn't say: the time decides.
        assert!(!return_front_stale(
            ms(1_000),
            ms(1_100),
            FINDER,
            CURSOR,
            -1
        ));
        // The give-back's AXFrontmost took hold in WindowServer while
        // NSWorkspace still names the app: its activate fallback still runs.
        assert!(!return_front_stale(
            ms(1_000),
            ms(1_300),
            FINDER,
            CURSOR,
            CURSOR
        ));
    }

    #[test]
    fn the_front_never_goes_back_to_another_agents_app() {
        assert_eq!(return_front_to(CURSOR, false), Some(CURSOR));
        assert_eq!(return_front_to(FINDER, true), None);
    }

    #[test]
    fn a_late_give_back_is_dropped() {
        // A main-thread stall handed the activation over 13 s late.
        let ms = Duration::from_millis;
        assert!(return_front_stale(
            ms(1_000),
            ms(3_001),
            FINDER,
            CURSOR,
            FINDER
        ));
        assert!(return_front_stale(
            ms(1_000),
            ms(14_000),
            FINDER,
            CURSOR,
            -1
        ));
    }

    #[test]
    fn a_give_back_stops_once_another_app_came_to_the_front() {
        // The user clicked Cursor's window since Finder came to the front, and
        // the give-back was to Stickies.
        let ms = Duration::from_millis;
        assert!(return_front_stale(
            ms(1_000),
            ms(1_100),
            FINDER,
            STICKIES,
            CURSOR
        ));
    }

    #[test]
    fn autofill_is_a_system_panel_and_other_apps_are_not() {
        assert!(is_system_panel(Some("com.apple.AutoFillPanelService"), &[]));
        assert!(!is_system_panel(Some("com.apple.finder"), &[]));
        assert!(!is_system_panel(None, &[]));
        assert!(is_system_panel(Some("e2e.panel"), &["e2e.panel"]));
    }

    #[test]
    fn a_panel_right_after_an_agents_action_gives_the_front_back() {
        let ms = Duration::from_millis;
        assert_eq!(
            panel_give_back_to(Some(CURSOR), PANEL, OWN, ms(1_000), None, false, ms(2_900)),
            Some(CURSOR)
        );
        // A press of the user's longer ago than that is no reason to keep it.
        assert_eq!(
            panel_give_back_to(
                Some(CURSOR),
                PANEL,
                OWN,
                ms(1_000),
                Some(ms(0)),
                false,
                ms(3_100)
            ),
            Some(CURSOR)
        );
    }

    #[test]
    fn a_panel_after_the_users_click_stays_though_an_agent_acted_since() {
        // The user clicks a field of their app at t0, another agent acts on
        // its own display 300 ms later, autofill presents at t0 + 800 ms:
        // the panel is the user's.
        let ms = Duration::from_millis;
        let t0 = ms(10_000);
        assert_eq!(
            panel_give_back_to(
                Some(CURSOR),
                PANEL,
                OWN,
                t0 + ms(300),
                Some(t0),
                false,
                t0 + ms(800)
            ),
            None
        );
    }

    #[test]
    fn a_panel_after_the_users_own_press_stays() {
        let ms = Duration::from_millis;
        assert_eq!(
            panel_give_back_to(
                Some(CURSOR),
                PANEL,
                OWN,
                ms(1_000),
                Some(ms(1_200)),
                false,
                ms(1_300)
            ),
            None
        );
    }

    #[test]
    fn a_panel_long_after_the_agents_action_stays() {
        let ms = Duration::from_millis;
        assert_eq!(
            panel_give_back_to(Some(CURSOR), PANEL, OWN, ms(1_000), None, false, ms(4_001)),
            None
        );
    }

    #[test]
    fn a_panel_agent_screen_brought_forward_stays() {
        let ms = Duration::from_millis;
        assert_eq!(
            panel_give_back_to(Some(CURSOR), PANEL, OWN, ms(1_000), None, true, ms(1_100)),
            None
        );
        // Never to Agent Screen, as after a click in the Viewer.
        assert_eq!(
            panel_give_back_to(Some(OWN), PANEL, OWN, ms(1_000), None, false, ms(1_100)),
            None
        );
    }

    fn key(front: i32, before: Option<u32>, now: Option<u32>, agents: bool) -> Option<u32> {
        key_window_after_give_back(KeyAfterGiveBack {
            front,
            to: CURSOR,
            before,
            now,
            on_agent_display: agents,
            app_shim: false,
        })
    }

    /// Round r28: Finder made itself the front app after an agent's
    /// Command-N; the front went back to Cursor, whose window stayed
    /// without key focus until the user clicked.
    #[test]
    fn a_give_back_makes_the_users_window_key_once_their_app_is_in_front() {
        assert_eq!(key(CURSOR, Some(7), Some(7), false), Some(7));
    }

    #[test]
    fn a_give_back_makes_no_window_key_while_another_app_is_in_front() {
        assert_eq!(key(FINDER, Some(7), Some(7), false), None);
        assert_eq!(key(OWN, Some(7), Some(7), false), None);
        assert_eq!(key(-1, Some(7), Some(7), false), None);
    }

    #[test]
    fn a_give_back_without_the_users_window_makes_none_key() {
        assert_eq!(key(CURSOR, None, None, false), None);
    }

    /// The user clicked another window of the app during the give-back,
    /// or the window closed: their choice stands.
    #[test]
    fn a_give_back_leaves_a_focus_that_changed_meanwhile() {
        assert_eq!(key(CURSOR, Some(7), Some(8), false), None);
        assert_eq!(key(CURSOR, Some(7), None, false), None);
    }

    #[test]
    fn a_give_back_never_makes_a_window_on_an_agent_display_key() {
        assert_eq!(key(CURSOR, Some(7), Some(7), true), None);
    }

    #[test]
    fn a_give_back_sends_no_make_key_to_a_browsers_web_app_shim() {
        let k = KeyAfterGiveBack {
            front: CURSOR,
            to: CURSOR,
            before: Some(7),
            now: Some(7),
            on_agent_display: false,
            app_shim: true,
        };
        assert_eq!(key_window_after_give_back(k), None);
    }

    #[test]
    fn browser_app_shims_are_known_by_executable_or_bundle_id() {
        assert!(is_browser_app_shim(Some("app_mode_loader"), None));
        assert!(is_browser_app_shim(
            None,
            Some("com.google.Chrome.app.abcdef")
        ));
        assert!(is_browser_app_shim(
            None,
            Some("com.microsoft.edgemac.app.x")
        ));
        assert!(is_browser_app_shim(None, Some("com.brave.Browser.app.x")));
        assert!(!is_browser_app_shim(
            Some("Google Chrome"),
            Some("com.google.Chrome")
        ));
        assert!(!is_browser_app_shim(
            Some("Cursor"),
            Some("com.todesktop.230313mzl4w4u92")
        ));
        assert!(!is_browser_app_shim(None, None));
    }
}
