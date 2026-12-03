//! The Transit Display (中转区, ADR 0031): the one hidden display where a
//! Handover waits when it returns without the user asking for it, while
//! the experimental setting is on. It belongs to no Agent Session. A window
//! there is the user's own window, out of sight: it goes to its return
//! location when the user activates its app or takes it back, and an Agent
//! Session takes it as it takes any of the user's windows. The display is
//! made when the first window needs it and ends when it is empty.
//!
//! The rules, one test each below:
//! 1. Setting off: home, always.
//! 2. Setting on: a Handover whose session stopped using its display goes
//!    to transit.
//! 3. A return the user asked for goes home.
//! 4. One the user had minimized goes to the Dock.
//! 5. The record keeps the original return location.
//! 6. In Use only for 2 minutes after the user's input on the display in
//!    the Viewer.
//! 7. Activating the app brings its windows home only on the user's gesture
//!    within 1.5 s.
//! 8. One display: a second return reuses it, a free Spare comes first, and
//!    a refused new display sends the window home.
//! 9. The display closes once its last window has left.
//! 10. Turning the setting off sends every window home first.
//! 11. A Transit Display with windows is busy.

use crate::model::{DisplayId, Home, WindowId, WindowTarget};
use std::collections::BTreeMap;

/// How recent the user's Dock click, app switch or launcher key must be
/// for an activation to bring the app's windows home (rule 7).
pub const GESTURE_MS: u64 = 1_500;

/// How long a window on the Transit Display is In Use after the user's
/// input on it in the Viewer (rule 6).
pub const VIEWER_IN_USE_MS: u64 = 120_000;

/// Why a Handover returns.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ReturnCause {
    /// Its Agent Session stopped using the display: `end_display` or a
    /// closed connection.
    SessionStopped,
    /// The user asked: Take Back, dismissing a display, or `window_access`
    /// `return` with their words.
    UserAsked,
}

/// Where a returning Handover goes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Dest {
    /// Its return location, as before the setting.
    Home,
    /// The Transit Display.
    Transit,
    /// Back into the Dock, where the user had minimized it (#221).
    Dock,
}

/// Rules 1 to 4, and the fallback of rule 8: `display_ready` is whether the
/// Transit Display exists or could be made.
pub fn dest(enabled: bool, cause: ReturnCause, home: Option<&Home>, display_ready: bool) -> Dest {
    if !enabled || cause == ReturnCause::UserAsked {
        return Dest::Home;
    }
    if home.is_some_and(|h| h.minimized) {
        return Dest::Dock;
    }
    if display_ready {
        Dest::Transit
    } else {
        Dest::Home
    }
}

/// What brought an app to the front.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Front {
    /// The user's click in the Dock, app switch or launcher key, `ms_ago`.
    /// A click on one of the app's own windows is not one: the user asked
    /// for that window.
    UserGesture { ms_ago: u64 },
    /// Agent Screen's own doing: an Input Loan, a front hold, a Keyboard
    /// Borrow, or an app it just brought forward or launched.
    Ours,
    /// Nothing known, as an app that activates itself.
    Unknown,
}

/// How long an activation of an app Agent Screen just brought forward is
/// still Agent Screen's own: macOS reports activations later (rule 7).
pub const OURS_MS: u64 = 2_000;

/// A press of the user's outside Agent Screen, as the global monitors saw
/// it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Press {
    /// A key, to the app with keyboard focus, `launcher` when that is a
    /// launcher such as Spotlight.
    Key {
        launcher: bool,
    },
    /// Command released after Command-Tab: the app switcher.
    AppSwitch,
    /// A click on a window, `opener` when its app is another one that opens
    /// apps: the Dock, Finder or a launcher.
    Click {
        opener: bool,
    },
    Unknown,
}

impl Press {
    /// Rule 7: a click in the Dock, the app switcher, or a key in a
    /// launcher. Typing in an app is none: an app that activates itself
    /// while the user types keeps its windows in transit.
    pub fn is_gesture(self) -> bool {
        matches!(
            self,
            Press::Key { launcher: true } | Press::AppSwitch | Press::Click { opener: true }
        )
    }
}

/// What brought an app to the front (rule 7). Agent Screen's own doing
/// wins: `holding`, an Input Loan, a front hold or a Keyboard Borrow on
/// it, or `ours_ms_ago`, when Agent Screen last brought it forward or
/// launched it. Else the user's most recent press among `presses`, each
/// with how long ago it was, decides: a gesture within `GESTURE_MS` brings
/// the app home, and anything newer than it, such as a click on the app's
/// own window, keeps its windows in transit.
pub fn front(
    holding: bool,
    ours_ms_ago: Option<u64>,
    presses: impl IntoIterator<Item = (Press, u64)>,
) -> Front {
    if holding || ours_ms_ago.is_some_and(|ms| ms <= OURS_MS) {
        return Front::Ours;
    }
    match presses
        .into_iter()
        .filter(|&(_, ms_ago)| ms_ago <= GESTURE_MS)
        .min_by_key(|&(_, ms_ago)| ms_ago)
    {
        Some((press, ms_ago)) if press.is_gesture() => Front::UserGesture { ms_ago },
        _ => Front::Unknown,
    }
}

/// The macOS key code of Tab.
pub const TAB: u16 = 48;
/// The macOS key code of Escape, which closes the app switcher unused.
pub const ESCAPE: u16 = 53;

/// The modifiers of one key event, as the input observer reads them.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Mods {
    pub command: bool,
    pub control: bool,
    pub option: bool,
}

/// Tells the app switcher from the user's key events, as the launch-time
/// input observer sees them before the Dock takes Command-Tab, whatever
/// app is in front: Tab down with Command held and neither Control nor
/// Option, then Command up. Escape before that closes the switcher with no
/// switch. A Command tap, Command-C, Command-Space or Command and a scroll
/// or click are none.
#[derive(Clone, Copy, Default, Debug)]
pub struct Switcher {
    /// Command is down.
    command: bool,
    /// Tab went down with Command held since Command went down.
    tabbed: bool,
}

impl Switcher {
    pub const fn new() -> Self {
        Self {
            command: false,
            tabbed: false,
        }
    }

    /// The modifiers changed. True when Command just came up after a
    /// Command-Tab: the user switched apps.
    pub fn modifiers(&mut self, mods: Mods) -> bool {
        if mods.command {
            self.command = true;
            return false;
        }
        let switched = self.command && self.tabbed;
        self.command = false;
        self.tabbed = false;
        switched
    }

    /// A key went down, with the modifiers it carried.
    pub fn key_down(&mut self, key: u16, mods: Mods) {
        self.command = mods.command;
        if !mods.command {
            self.tabbed = false;
        } else if key == TAB && !mods.control && !mods.option {
            self.tabbed = true;
        } else if key == ESCAPE {
            self.tabbed = false;
        }
    }
}

/// Where the Transit Display comes from for a return (rule 8).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Source {
    /// The one that exists.
    Reuse(DisplayId),
    /// A free Spare of the default size.
    Spare,
    /// A new display, which the display budget allows.
    New,
}

/// One window on the Transit Display.
#[derive(Clone, PartialEq, Debug)]
pub struct InTransit {
    pub target: WindowTarget,
    /// Where it returns to: the place it had before its first Handover.
    pub home: Option<Home>,
    /// The Display Label it came from.
    pub from_label: String,
    pub since_ms: u64,
}

#[derive(Clone, Debug, Default)]
pub struct Transit {
    /// The user's experimental setting.
    pub enabled: bool,
    /// The one slot (rule 8).
    pub display: Option<DisplayId>,
    windows: BTreeMap<WindowId, InTransit>,
    /// Returns on their way to the display, which keep it while they move.
    arriving: usize,
    /// The user's last input on the display in the Viewer (rule 6).
    viewer_input_ms: Option<u64>,
}

impl Transit {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            ..Self::default()
        }
    }

    /// Rule 8: the display a return goes to, or None for home.
    pub fn source(&self, free_spare: bool, budget_allows: bool) -> Option<Source> {
        if let Some(id) = self.display {
            Some(Source::Reuse(id))
        } else if free_spare {
            Some(Source::Spare)
        } else if budget_allows {
            Some(Source::New)
        } else {
            None
        }
    }

    /// A return is on its way: the display stays while it moves.
    pub fn begin_arrival(&mut self) {
        self.arriving += 1;
    }

    pub fn end_arrival(&mut self) {
        self.arriving = self.arriving.saturating_sub(1);
    }

    /// A window reached display `display`, which takes the slot.
    pub fn arrive(&mut self, display: DisplayId, window: InTransit) {
        self.display = Some(display);
        self.windows.insert(window.target.window_id, window);
    }

    /// A window left the display: taken back, taken by a session, sent
    /// home or closed.
    pub fn leave(&mut self, window: WindowId) -> Option<InTransit> {
        self.windows.remove(&window)
    }

    pub fn holds(&self, window: WindowId) -> bool {
        self.windows.contains_key(&window)
    }

    /// Rule 5: a session that takes the window gets a Handover with this
    /// home, never the Transit Display's frame.
    pub fn home_of(&self, window: WindowId) -> Option<&Home> {
        self.windows.get(&window).and_then(|w| w.home.as_ref())
    }

    pub fn windows(&self) -> impl Iterator<Item = &InTransit> {
        self.windows.values()
    }

    pub fn count(&self) -> usize {
        self.windows.len()
    }

    /// Rule 7: the windows of `pid` to send home as it comes to the front.
    pub fn on_activated(&self, pid: i32, front: Front) -> Vec<WindowId> {
        match front {
            Front::UserGesture { ms_ago } if ms_ago <= GESTURE_MS => self
                .windows
                .values()
                .filter(|w| w.target.pid == pid)
                .map(|w| w.target.window_id)
                .collect(),
            _ => Vec::new(),
        }
    }

    /// The user's input on the display in the Viewer, at `now_ms`.
    pub fn viewer_input(&mut self, now_ms: u64) {
        self.viewer_input_ms = Some(now_ms);
    }

    /// Rule 6: whether a window here is In Use at `now_ms`. Nothing else
    /// makes it so: the user can't reach it outside the Viewer.
    pub fn in_use(&self, window: WindowId, now_ms: u64) -> bool {
        self.holds(window)
            && self
                .viewer_input_ms
                .is_some_and(|at| now_ms.saturating_sub(at) < VIEWER_IN_USE_MS)
    }

    /// Rule 9: whether the display should close now.
    pub fn closes(&self) -> bool {
        self.display.is_some() && self.windows.is_empty() && self.arriving == 0
    }

    /// The display went: the slot is free and nothing is on it.
    pub fn closed(&mut self) {
        self.display = None;
        self.windows.clear();
        self.viewer_input_ms = None;
    }

    /// Rule 10: turn the setting on or off. Off returns every window, to
    /// send home before anything else.
    pub fn set_enabled(&mut self, on: bool) -> Vec<InTransit> {
        self.enabled = on;
        if on {
            Vec::new()
        } else {
            std::mem::take(&mut self.windows).into_values().collect()
        }
    }

    /// Rule 11: busy for ADR 0026's old-side freeze while it has windows.
    pub fn busy(&self) -> bool {
        self.display.is_some() && (!self.windows.is_empty() || self.arriving > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Rect;

    fn home(minimized: bool) -> Home {
        Home {
            frame: Rect::new(100.0, 80.0, 600.0, 400.0),
            workspace: Some("2".into()),
            minimized,
        }
    }

    fn window(pid: i32, id: WindowId) -> InTransit {
        InTransit {
            target: WindowTarget { pid, window_id: id },
            home: Some(home(false)),
            from_label: "Codex · Report".into(),
            since_ms: 0,
        }
    }

    #[test]
    fn rule_1_setting_off_always_goes_home() {
        for cause in [ReturnCause::SessionStopped, ReturnCause::UserAsked] {
            for minimized in [false, true] {
                assert_eq!(dest(false, cause, Some(&home(minimized)), true), Dest::Home);
            }
        }
        assert_eq!(
            dest(false, ReturnCause::SessionStopped, None, true),
            Dest::Home
        );
    }

    #[test]
    fn rule_2_a_session_stopping_sends_it_to_transit() {
        let h = home(false);
        assert_eq!(
            dest(true, ReturnCause::SessionStopped, Some(&h), true),
            Dest::Transit
        );
        assert_eq!(
            dest(true, ReturnCause::SessionStopped, None, true),
            Dest::Transit
        );
    }

    #[test]
    fn rule_3_a_return_the_user_asked_for_goes_home() {
        assert_eq!(
            dest(true, ReturnCause::UserAsked, Some(&home(false)), true),
            Dest::Home
        );
    }

    #[test]
    fn rule_4_a_minimized_handover_goes_to_the_dock() {
        assert_eq!(
            dest(true, ReturnCause::SessionStopped, Some(&home(true)), true),
            Dest::Dock
        );
        // The user's word still sends it home, which is the Dock for it.
        assert_eq!(
            dest(true, ReturnCause::UserAsked, Some(&home(true)), true),
            Dest::Home
        );
    }

    #[test]
    fn rule_5_the_record_keeps_the_original_return_location() {
        let mut transit = Transit::new(true);
        transit.arrive(9, window(40, 7));
        assert_eq!(transit.home_of(7), Some(&home(false)));
        assert_eq!(transit.leave(7).and_then(|w| w.home), Some(home(false)));
        assert_eq!(transit.home_of(7), None);
    }

    #[test]
    fn rule_6_in_use_only_after_the_users_viewer_input() {
        let mut transit = Transit::new(true);
        transit.arrive(9, window(40, 7));
        assert!(!transit.in_use(7, 5_000));
        transit.viewer_input(10_000);
        assert!(transit.in_use(7, 10_000 + VIEWER_IN_USE_MS - 1));
        assert!(!transit.in_use(7, 10_000 + VIEWER_IN_USE_MS));
        // Never for a window that isn't there.
        assert!(!transit.in_use(8, 10_000));
    }

    #[test]
    fn rule_7_only_the_users_gesture_brings_the_app_home() {
        let mut transit = Transit::new(true);
        transit.arrive(9, window(40, 7));
        transit.arrive(9, window(40, 8));
        transit.arrive(9, window(41, 9));
        let gesture = |ms_ago| Front::UserGesture { ms_ago };
        assert_eq!(transit.on_activated(40, gesture(0)), vec![7, 8]);
        assert_eq!(transit.on_activated(40, gesture(GESTURE_MS)), vec![7, 8]);
        assert!(transit.on_activated(40, gesture(GESTURE_MS + 1)).is_empty());
        assert!(transit.on_activated(40, Front::Ours).is_empty());
        assert!(transit.on_activated(40, Front::Unknown).is_empty());
        assert!(transit.on_activated(42, gesture(0)).is_empty());
    }

    #[test]
    fn rule_7_typing_in_an_app_is_no_gesture() {
        let typing = Press::Key { launcher: false };
        assert_eq!(front(false, None, [(typing, 0)]), Front::Unknown);
        let own_click = Press::Click { opener: false };
        assert_eq!(front(false, None, [(own_click, 0)]), Front::Unknown);
        for gesture in [
            Press::Key { launcher: true },
            Press::AppSwitch,
            Press::Click { opener: true },
        ] {
            assert_eq!(
                front(false, None, [(typing, 300), (gesture, 10)]),
                Front::UserGesture { ms_ago: 10 }
            );
            assert_eq!(
                front(false, None, [(gesture, GESTURE_MS + 1)]),
                Front::Unknown
            );
        }
        assert_eq!(front(false, None, []), Front::Unknown);
    }

    #[test]
    fn rule_7_agent_screens_own_activation_wins() {
        let dock = [(Press::Click { opener: true }, 0)];
        assert_eq!(front(true, None, dock), Front::Ours);
        assert_eq!(front(false, Some(OURS_MS), dock), Front::Ours);
        assert_eq!(
            front(false, Some(OURS_MS + 1), dock),
            Front::UserGesture { ms_ago: 0 }
        );
    }

    #[test]
    fn rule_7_the_most_recent_press_decides() {
        let dock = Press::Click { opener: true };
        let own_click = Press::Click { opener: false };
        let typing = Press::Key { launcher: false };
        // A newer click on the app's own window: the user asked for that
        // window, and its windows in transit stay.
        assert_eq!(
            front(false, None, [(dock, 900), (own_click, 100)]),
            Front::Unknown
        );
        assert_eq!(
            front(false, None, [(own_click, 100), (dock, 900)]),
            Front::Unknown
        );
        assert_eq!(
            front(false, None, [(Press::AppSwitch, 400), (typing, 50)]),
            Front::Unknown
        );
        // An older one doesn't matter.
        assert_eq!(
            front(false, None, [(own_click, 900), (dock, 100)]),
            Front::UserGesture { ms_ago: 100 }
        );
        // Nor one past the window.
        assert_eq!(
            front(false, None, [(own_click, GESTURE_MS + 1), (dock, 100)]),
            Front::UserGesture { ms_ago: 100 }
        );
    }

    fn cmd(command: bool) -> Mods {
        Mods {
            command,
            ..Mods::default()
        }
    }

    #[test]
    fn rule_7_command_tab_is_the_app_switcher() {
        let mut s = Switcher::new();
        // Command-Tab, Tab twice, then Command up.
        assert!(!s.modifiers(cmd(true)));
        s.key_down(TAB, cmd(true));
        s.key_down(TAB, cmd(true));
        assert!(s.modifiers(cmd(false)));
        // Command-Shift-Tab: Shift changes the modifiers, not the switch.
        assert!(!s.modifiers(cmd(true)));
        s.key_down(TAB, cmd(true));
        assert!(!s.modifiers(cmd(true)));
        assert!(s.modifiers(cmd(false)));
        // Only once per switch.
        assert!(!s.modifiers(cmd(false)));
    }

    #[test]
    fn rule_7_other_command_use_is_no_app_switch() {
        let mut s = Switcher::new();
        // A bare Command tap, as before Command and a scroll, a click or
        // a hover, which send no key.
        assert!(!s.modifiers(cmd(true)));
        assert!(!s.modifiers(cmd(false)));
        // Command-C and Command-Space.
        for key in [8, 49] {
            assert!(!s.modifiers(cmd(true)));
            s.key_down(key, cmd(true));
            assert!(!s.modifiers(cmd(false)));
        }
        // Control-Command-Tab and Option-Command-Tab.
        for mods in [
            Mods {
                command: true,
                control: true,
                option: false,
            },
            Mods {
                command: true,
                control: false,
                option: true,
            },
        ] {
            assert!(!s.modifiers(mods));
            s.key_down(TAB, mods);
            assert!(!s.modifiers(cmd(false)));
        }
        // Escape closes the switcher with no switch.
        assert!(!s.modifiers(cmd(true)));
        s.key_down(TAB, cmd(true));
        s.key_down(ESCAPE, cmd(true));
        assert!(!s.modifiers(cmd(false)));
        // Tab alone, then Command.
        s.key_down(TAB, cmd(false));
        assert!(!s.modifiers(cmd(true)));
        assert!(!s.modifiers(cmd(false)));
    }

    #[test]
    fn rule_8_one_display_spare_first_and_home_when_refused() {
        let mut transit = Transit::new(true);
        assert_eq!(transit.source(true, true), Some(Source::Spare));
        assert_eq!(transit.source(false, true), Some(Source::New));
        assert_eq!(transit.source(false, false), None);
        assert_eq!(
            dest(true, ReturnCause::SessionStopped, Some(&home(false)), false),
            Dest::Home
        );
        transit.arrive(9, window(40, 7));
        // A second return reuses it, whatever the budget says.
        assert_eq!(transit.source(false, false), Some(Source::Reuse(9)));
        transit.arrive(9, window(41, 8));
        assert_eq!(transit.display, Some(9));
        assert_eq!(transit.count(), 2);
    }

    #[test]
    fn rule_9_the_display_closes_when_its_last_window_leaves() {
        let mut transit = Transit::new(true);
        assert!(!transit.closes());
        transit.display = Some(9);
        transit.begin_arrival();
        // A window on its way keeps it.
        assert!(!transit.closes());
        transit.arrive(9, window(40, 7));
        transit.end_arrival();
        assert!(!transit.closes());
        transit.leave(7);
        assert!(transit.closes());
        transit.closed();
        assert_eq!(transit.display, None);
        assert!(!transit.closes());
    }

    #[test]
    fn rule_10_turning_it_off_sends_every_window_home() {
        let mut transit = Transit::new(true);
        transit.arrive(9, window(40, 7));
        transit.arrive(9, window(41, 8));
        assert!(transit.set_enabled(true).is_empty());
        let home: Vec<WindowId> = transit
            .set_enabled(false)
            .iter()
            .map(|w| w.target.window_id)
            .collect();
        assert_eq!(home, vec![7, 8]);
        assert!(!transit.enabled);
        assert_eq!(transit.count(), 0);
        assert!(transit.closes());
    }

    #[test]
    fn rule_11_a_transit_display_with_windows_is_busy() {
        let mut transit = Transit::new(true);
        assert!(!transit.busy());
        transit.arrive(9, window(40, 7));
        assert!(transit.busy());
        transit.leave(7);
        assert!(!transit.busy());
    }
}
