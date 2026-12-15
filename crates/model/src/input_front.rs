//! An app the agent's input brought to the front (#466). A key, click or
//! menu action of an agent's, posted to an app in the background, can make
//! the app activate itself: Command-F in Finder opens a search window and
//! makes Finder the active app. Finder then stayed in front for 10 minutes
//! while the user typed into Stickies on their screen, and their keys went
//! to Finder. Agent Screen gives the front back to the app the user had in
//! front, as for a launch (`launch_front`), when the app has a window new
//! since the input or its focused window sits on an Agent Display, unless
//! the user brought the app forward themselves or Agent Screen did.
//!
//! The keys the user typed while the app held the front went to it only
//! because it was in front: they count for the app the user had in front,
//! not as the user acting on the app (ADR 0007). Read as theirs, they left
//! the search window on the user's screen.

#[cfg(not(test))]
use crate::prelude::*;
use core::time::Duration;

use crate::launch_front::{GIVE_BACK, RETURN_FRONT_WITHIN, give_back_to};

/// How long after the agent's last input to an app the app's activation is
/// still that input's doing: Finder activated about 0.7 s after Command-F.
/// As long as a display counts as just driven (`new_window::ACTION_WINDOW`).
pub const INPUT_AFTER: Duration = Duration::from_secs(3);

/// How long after the app came to the front its windows may take to show
/// the input brought it: an app may activate itself a moment before the
/// window its input opened shows.
pub const FOCUS_SETTLES: Duration = Duration::from_millis(500);

/// Whether the app's windows, once it came to the front, show the agent's
/// input brought it: one of its windows on screen, `windows`, didn't exist
/// at the input (`existed`), as Finder's search window, or its focused
/// window `focused` sits on an Agent Display (`on_agent_display`). The
/// focused window alone can't tell: after each agent key Agent Screen
/// hands the app's focus back to the user's window (ADR 0001), and Finder
/// came to the front after Command-F with the user's own window focused.
/// The user's Command-Tab, an `AeroSpace` focus key, a Notification Center
/// banner, Stage Manager or `open` from a terminal bring forward an app
/// whose windows were all there before: the app is theirs to keep in
/// front, though no event monitor sees them switch.
pub fn agents_window(
    focused: Option<u32>,
    windows: &[u32],
    existed: impl Fn(u32) -> bool,
    on_agent_display: impl Fn(u32) -> bool,
) -> bool {
    windows.iter().any(|&w| !existed(w)) || focused.is_some_and(on_agent_display)
}

/// How long past `FOCUS_SETTLES` the give-back still waits for the app's
/// answer to a focused-window read that is under way: the read runs under
/// the 1 s Accessibility timeout. `FOCUS_SETTLES` and this stay within
/// `launch_front::RETURN_FRONT_WITHIN`.
pub const FOCUS_ANSWER_LATE: Duration = Duration::from_millis(1_100);

/// Whether the focused-window reader reads again, having made `reads`
/// reads, at `now` with its deadline `until`: always at least once, then
/// until the deadline. The main thread may reach the give-back after the
/// deadline passed, stalled between the activation and its check; with
/// no read at all the verdict would come at once without the app's
/// focused window, and an app whose focused window sits on an Agent
/// Display would keep the front and the user's keys.
pub fn read_focus_again<T: Ord + Copy>(reads: usize, now: T, until: T) -> bool {
    reads == 0 || now < until
}

/// The give-back's verdict on the app's windows `elapsed` after it came to
/// the front: true as soon as they show the input brought it
/// (`agents_window`), false once `FOCUS_SETTLES` passed without that, and
/// `None` while it may still show. `focused` is the app's latest answer,
/// `None` while it gave none: an app busy opening the window the input
/// asked for answers late, as Finder after New Finder Window took up to a
/// second (r19), and `WindowServer`'s list of its windows doesn't wait on
/// it. The user typed into Finder meanwhile. While a read is still under
/// way (`focus_pending`), the verdict waits for its answer up to
/// `FOCUS_ANSWER_LATE` past `FOCUS_SETTLES`: an app that opened no window
/// but whose focused window is on an Agent Display must still give the
/// front back once it answers.
pub fn settled(
    focused: Option<u32>,
    focus_pending: bool,
    windows: &[u32],
    existed: impl Fn(u32) -> bool,
    on_agent_display: impl Fn(u32) -> bool,
    elapsed: Duration,
) -> Option<bool> {
    if agents_window(focused, windows, existed, on_agent_display) {
        Some(true)
    } else if elapsed < FOCUS_SETTLES
        || (focus_pending && elapsed < FOCUS_SETTLES + FOCUS_ANSWER_LATE)
    {
        None
    } else {
        Some(false)
    }
}

/// An app's activation right after the agent's input to it, as
/// `give_back_after_input` weighs it.
#[derive(Clone, Copy, Debug)]
pub struct AfterInput<T> {
    /// The app that came to the front.
    pub pid: i32,
    /// The app the user had in front before it.
    pub previous: Option<i32>,
    /// `previous` is an agent's app too: one an agent started on its
    /// display, or the agents' browser instance.
    pub previous_agents: bool,
    /// Agent Screen's own pid.
    pub own: i32,
    /// When the agent's last input reached `pid`.
    pub input_at: Option<T>,
    /// When `pid` came to the front.
    pub activated_at: T,
    /// The app's windows show the input brought it (`agents_window`).
    pub agents_window: bool,
    /// Who else brought `pid` forward, if anyone did.
    pub brought: Option<Brought>,
}

/// Who brought an app forward, other than the agent's input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Brought {
    /// Agent Screen itself: an Input Loan, a Keyboard Borrow or a front
    /// hold.
    Ours,
    /// The user, with a click or launcher key the monitors saw.
    User,
}

/// The app to give the front back to, deciding at `now`: `previous`, when
/// the agent's last input reached the app `INPUT_AFTER` or less before it
/// came to the front and its windows show that input's doing, unless
/// Agent Screen itself brought it forward or the user did, as
/// `launch_front::give_back_to` says. Never to another agent's app: the
/// front would only move from one agent's app to the next, and it kept
/// the user's keys (`launch_front::return_front_to`). Never once the
/// decision comes `RETURN_FRONT_WITHIN` after the activation: the user may
/// have moved on (`launch_front::return_front_stale`).
pub fn give_back_after_input<T>(a: &AfterInput<T>, now: T) -> Option<i32>
where
    T: Copy + Ord + core::ops::Add<Duration, Output = T>,
{
    let input = a
        .input_at
        .is_some_and(|at| at + INPUT_AFTER >= a.activated_at);
    if a.previous_agents || now > a.activated_at + RETURN_FRONT_WITHIN {
        return None;
    }
    give_back_to(
        a.previous,
        a.pid,
        a.own,
        input && a.agents_window,
        a.brought == Some(Brought::Ours),
        a.brought == Some(Brought::User),
    )
}

/// How long an input stays known: past `INPUT_AFTER`, for an activation
/// the Shell handles late.
pub const INPUT_KEPT: Duration = Duration::from_secs(10);

/// Inputs to one app closer together than this keep one entry in `Inputs`.
pub const INPUT_SPACING: Duration = Duration::from_millis(50);

/// The agents' recent inputs to each app, a posted key or click or an
/// element action, with the lists of windows there were before them, `W`.
/// The agent may post more keys between the app's activation and the
/// moment Agent Screen weighs it, and a window list taken after the input
/// that opened a window already holds that window: so each input and each
/// list stays known `INPUT_KEPT`, and an activation is weighed against the
/// first input `INPUT_AFTER` or less before it and the list from before
/// that input.
#[derive(Clone, Debug)]
pub struct Inputs<T, W> {
    inputs: Vec<(i32, T)>,
    lists: Vec<(i32, T, W)>,
}

impl<T, W> Default for Inputs<T, W> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T, W> Inputs<T, W> {
    pub const fn new() -> Self {
        Self {
            inputs: Vec::new(),
            lists: Vec::new(),
        }
    }
}

impl<T, W> Inputs<T, W>
where
    T: Copy + Ord + core::ops::Add<Duration, Output = T>,
    W: Clone,
{
    /// Whether an input to `pid` at `now` needs a new list of windows
    /// first: none was taken for it in the last `INPUT_AFTER`.
    pub fn needs_list(&self, pid: i32, now: T) -> bool {
        !self
            .lists
            .iter()
            .any(|&(p, at, _)| p == pid && at <= now && at + INPUT_AFTER >= now)
    }

    /// The agent's input is about to reach `pid` at `now`, with `list`, the
    /// windows there are, when `needs_list` asked for one.
    pub fn note(&mut self, pid: i32, now: T, list: Option<W>) {
        self.inputs.retain(|&(_, at)| at + INPUT_KEPT >= now);
        // A kept input may need a list up to `INPUT_AFTER` older than it.
        self.lists
            .retain(|(_, at, _)| *at + INPUT_KEPT + INPUT_AFTER >= now);
        if let Some(list) = list {
            self.lists.push((pid, now, list));
        }
        // `before` needs a run's first input only: a fast `type` posting a
        // key every few ms keeps one entry per `INPUT_SPACING`, so the scans
        // under the lock stay short.
        let recent = self
            .inputs
            .iter()
            .rev()
            .find(|&&(p, _)| p == pid)
            .is_some_and(|&(_, at)| at + INPUT_SPACING > now);
        if !recent {
            self.inputs.push((pid, now));
        }
    }

    /// The input an activation of `pid` at `at` may be the doing of: the
    /// first of the agent's inputs to it `INPUT_AFTER` or less before `at`,
    /// with the windows there were before it, the latest list taken at or
    /// before it.
    pub fn before(&self, pid: i32, at: T) -> Option<(T, W)> {
        let first = self
            .inputs
            .iter()
            .filter(|&&(p, i)| p == pid && i <= at && i + INPUT_AFTER >= at)
            .map(|&(_, i)| i)
            .min()?;
        self.lists
            .iter()
            .filter(|(p, l, _)| *p == pid && *l <= first)
            .max_by_key(|(_, l, _)| *l)
            .map(|(_, _, w)| (first, w.clone()))
    }
}

/// How long after a give-back ends a key of the user's to the app still
/// counts for the app they had in front: the key monitor names the front app
/// as macOS last reported it, and macOS reports the activation late.
pub const KEYS_LAG: Duration = Duration::from_millis(500);

/// How long a span stays known after it ends: the launch's watch reads the
/// user's presses up to `new_window::RESOLVE_BY` back.
pub const KEEP: Duration = Duration::from_secs(60);

/// The spans in which an app held the front by an agent's doing, until
/// Agent Screen gave it back, with the app the user had in front. One
/// entry per give-back.
#[derive(Clone, Debug)]
pub struct Taken<T> {
    held: Vec<Span<T>>,
}

#[derive(Clone, Copy, Debug)]
struct Span<T> {
    pid: i32,
    previous: i32,
    from: T,
    until: Option<T>,
}

impl<T> Default for Taken<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Taken<T> {
    pub const fn new() -> Self {
        Self { held: Vec::new() }
    }
}

impl<T> Taken<T>
where
    T: Copy + Ord + core::ops::Add<Duration, Output = T>,
{
    /// `pid` came to the front at `from` by an agent's doing, and the front
    /// goes back to `previous`.
    pub fn begin(&mut self, pid: i32, previous: i32, from: T) {
        self.held
            .retain(|s| s.until.unwrap_or(s.from + GIVE_BACK) + KEYS_LAG + KEEP > from);
        self.held.push(Span {
            pid,
            previous,
            from,
            until: None,
        });
    }

    /// No give-back from `pid`, which came to the front at `from`: the user
    /// or Agent Screen brought it, or no window shows the agent's input
    /// did. The keys the user typed to it meanwhile were theirs for it.
    pub fn cancel(&mut self, pid: i32, from: T) {
        self.held
            .retain(|s| !(s.pid == pid && s.from == from && s.until.is_none()));
    }

    /// The give-back from `pid` ended at `at`, whether `previous` came back
    /// to the front or not.
    pub fn end(&mut self, pid: i32, at: T) {
        for s in self.held.iter_mut().filter(|s| s.pid == pid) {
            s.until.get_or_insert(at);
        }
    }

    /// The app a key of the user's that went to `pid` at `at` was meant for:
    /// the app they had in front, while `pid` held the front by an agent's
    /// doing, through `KEYS_LAG` after the give-back ended. None for a key
    /// the user typed to `pid` itself.
    pub fn meant(&self, pid: i32, at: T) -> Option<i32> {
        self.held
            .iter()
            .rev()
            .find(|s| s.pid == pid && at >= s.from && s.until.is_none_or(|u| at <= u + KEYS_LAG))
            .map(|s| s.previous)
    }
}

/// How the give-back of an app that came to the front ended, for the
/// reminder that may show after it (`remind_after`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GiveBackEnd {
    /// No give-back ran: there was no app before it, or the same app.
    NotTried,
    /// The decision kept the app in front.
    Kept,
    /// The front went back to the app before.
    Returned,
    /// The give-back stopped before the front came back. `user` says the
    /// user brought the app forward meanwhile, as with a Dock click.
    Stopped { user: bool },
}

/// Whether Peek may show for an app once its give-back ended as `end`,
/// the app being in front then (`still_front`). An activation the agent's
/// input caused shows no Peek over the user's work; the user's own switch
/// to the app during the give-back, or an activation with no app to give
/// back to, does.
pub fn remind_after(end: GiveBackEnd, still_front: bool) -> bool {
    still_front
        && match end {
            GiveBackEnd::NotTried | GiveBackEnd::Kept => true,
            GiveBackEnd::Returned => false,
            GiveBackEnd::Stopped { user } => user,
        }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_agents_give_back_shows_no_peek() {
        assert!(!remind_after(GiveBackEnd::Returned, false));
        assert!(!remind_after(GiveBackEnd::Returned, true));
        assert!(!remind_after(GiveBackEnd::Stopped { user: false }, true));
    }

    #[test]
    fn the_users_switch_during_a_give_back_shows_peek() {
        assert!(remind_after(GiveBackEnd::Stopped { user: true }, true));
        // The user moved on to a third app: nothing to point at.
        assert!(!remind_after(GiveBackEnd::Stopped { user: true }, false));
    }

    #[test]
    fn no_app_before_shows_peek() {
        assert!(remind_after(GiveBackEnd::NotTried, true));
        assert!(remind_after(GiveBackEnd::Kept, true));
        assert!(!remind_after(GiveBackEnd::NotTried, false));
    }

    const FINDER: i32 = 300;
    const STICKIES: i32 = 400;
    const OWN: i32 = 100;
    const NOTES: i32 = 500;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// Command-F to Finder at 1 s; Finder came to the front at
    /// `activated` ms with its new search window focused.
    fn search(activated: u64) -> AfterInput<Duration> {
        AfterInput {
            pid: FINDER,
            previous: Some(STICKIES),
            previous_agents: false,
            own: OWN,
            input_at: Some(ms(1_000)),
            activated_at: ms(activated),
            agents_window: true,
            brought: None,
        }
    }

    #[test]
    fn an_app_that_activates_itself_after_the_agents_key_gives_the_front_back() {
        assert_eq!(
            give_back_after_input(&search(1_700), ms(1_750)),
            Some(STICKIES)
        );
        assert_eq!(
            give_back_after_input(&search(4_000), ms(4_100)),
            Some(STICKIES),
            "up to INPUT_AFTER after the input"
        );
    }

    #[test]
    fn a_new_window_decides_before_the_busy_app_names_its_focus() {
        // r19: Finder came to the front after New Finder Window; its new
        // window 38040 showed in WindowServer's list while Finder, busy
        // opening it, hadn't answered which window is focused.
        let existed = |w: u32| w != 38_040;
        let agents = |w: u32| w == 37_798;
        assert_eq!(
            settled(None, true, &[37_798, 38_040], existed, agents, ms(120)),
            Some(true)
        );
        assert_eq!(
            settled(Some(37_798), false, &[37_798], existed, agents, ms(40)),
            Some(true),
            "its focused window on an Agent Display decides too"
        );
    }

    #[test]
    fn the_verdict_waits_for_the_windows_until_focus_settles() {
        let existed = |_: u32| true;
        let agents = |_: u32| false;
        assert_eq!(settled(None, false, &[7], existed, agents, ms(499)), None);
        assert_eq!(settled(Some(7), true, &[7], existed, agents, ms(499)), None);
        assert_eq!(
            settled(Some(7), false, &[7], existed, agents, FOCUS_SETTLES),
            Some(false)
        );
        assert_eq!(
            settled(None, false, &[7], existed, agents, FOCUS_SETTLES),
            Some(false),
            "no read under way: nothing more to wait for"
        );
    }

    #[test]
    fn a_give_back_reached_late_still_reads_the_focused_window_once() {
        // The main thread reached the give-back 600 ms after the activation,
        // past the reader's deadline at 500 ms.
        let until = ms(500);
        assert!(read_focus_again(0, ms(600), until), "one read, late or not");
        assert!(!read_focus_again(1, ms(600), until));
        assert!(read_focus_again(3, ms(400), until));
        // That read is under way: the verdict waits for its answer, which
        // names a focused window on an Agent Display.
        let existed = |_: u32| true;
        let agents = |w: u32| w == 9;
        assert_eq!(settled(None, true, &[9], existed, agents, ms(600)), None);
        assert_eq!(
            settled(Some(9), false, &[9], existed, agents, ms(900)),
            Some(true)
        );
    }

    #[test]
    fn a_focus_answer_after_focus_settles_still_counts() {
        // No new window; the app's focused window 9 is on an Agent Display,
        // and its answer comes 900 ms after it came to the front.
        let existed = |_: u32| true;
        let agents = |w: u32| w == 9;
        assert_eq!(
            settled(None, true, &[9], existed, agents, ms(700)),
            None,
            "a read under way is waited for past FOCUS_SETTLES"
        );
        assert_eq!(
            settled(Some(9), false, &[9], existed, agents, ms(900)),
            Some(true)
        );
        assert_eq!(
            settled(
                None,
                true,
                &[9],
                existed,
                agents,
                FOCUS_SETTLES + FOCUS_ANSWER_LATE
            ),
            Some(false),
            "never past FOCUS_ANSWER_LATE"
        );
        assert!(FOCUS_SETTLES + FOCUS_ANSWER_LATE < RETURN_FRONT_WITHIN);
    }

    #[test]
    fn an_app_the_agent_didnt_just_drive_keeps_the_front() {
        let none = AfterInput {
            input_at: None,
            ..search(1_700)
        };
        assert_eq!(give_back_after_input(&none, ms(1_750)), None);
        assert_eq!(give_back_after_input(&search(4_001), ms(4_050)), None);
    }

    #[test]
    fn an_existing_window_the_user_switched_to_keeps_the_front() {
        // Command-Tab to Finder 0.2 s after the agent's key: its focused
        // window is the user's, there before the key.
        let switched = AfterInput {
            agents_window: false,
            ..search(1_200)
        };
        assert_eq!(give_back_after_input(&switched, ms(1_250)), None);
    }

    #[test]
    fn the_users_choice_or_agent_screens_own_keeps_the_front() {
        let after = |brought| {
            give_back_after_input(
                &AfterInput {
                    brought: Some(brought),
                    ..search(1_200)
                },
                ms(1_250),
            )
        };
        assert_eq!(
            after(Brought::User),
            None,
            "the user clicked a Finder window"
        );
        assert_eq!(after(Brought::Ours), None, "an Input Loan brought it");
        // Never to Agent Screen, as after a click in the Viewer.
        let over_own = AfterInput {
            previous: Some(OWN),
            ..search(1_200)
        };
        assert_eq!(give_back_after_input(&over_own, ms(1_250)), None);
    }

    #[test]
    fn the_front_never_goes_back_to_another_agents_app() {
        // Notes, which an agent started, was in front: it would keep the
        // user's keys.
        let after_notes = AfterInput {
            previous: Some(NOTES),
            previous_agents: true,
            ..search(1_200)
        };
        assert_eq!(give_back_after_input(&after_notes, ms(1_250)), None);
    }

    #[test]
    fn a_late_decision_leaves_the_front() {
        assert_eq!(
            give_back_after_input(&search(1_200), ms(3_200)),
            Some(STICKIES)
        );
        assert_eq!(
            give_back_after_input(&search(1_200), ms(3_201)),
            None,
            "past RETURN_FRONT_WITHIN"
        );
    }

    #[test]
    fn a_new_window_or_one_on_an_agent_display_is_the_inputs_doing() {
        const SEARCH: u32 = 90;
        const USERS: u32 = 10;
        const ON_DISPLAY: u32 = 20;
        let existed = |w: u32| w == USERS || w == ON_DISPLAY;
        let on_display = |w: u32| w == ON_DISPLAY;
        assert!(
            agents_window(
                Some(SEARCH),
                &[USERS, ON_DISPLAY, SEARCH],
                existed,
                on_display
            ),
            "a new window, focused"
        );
        assert!(
            agents_window(
                Some(USERS),
                &[USERS, ON_DISPLAY, SEARCH],
                existed,
                on_display
            ),
            "a new window, with focus handed back to the user's window"
        );
        assert!(
            agents_window(Some(ON_DISPLAY), &[USERS, ON_DISPLAY], existed, on_display),
            "focus on an Agent Display, as after the agent's click in it"
        );
        assert!(
            !agents_window(Some(USERS), &[USERS, ON_DISPLAY], existed, on_display),
            "the user's own window, all there before, as after Command-Tab"
        );
        assert!(
            !agents_window(None, &[USERS], existed, on_display),
            "no focused window, none new"
        );
    }

    /// Window lists: the ids of every window there was.
    type List = &'static [u32];
    const USERS: List = &[10];
    const WITH_SEARCH: List = &[10, 90];

    /// Note an input to `pid` at `now`, with a list when it needs one.
    fn note(inputs: &mut Inputs<Duration, List>, pid: i32, now: u64, list: List) {
        let list = inputs.needs_list(pid, ms(now)).then_some(list);
        inputs.note(pid, ms(now), list);
    }

    #[test]
    fn a_key_after_the_activation_leaves_the_input_that_brought_it() {
        // Command-F at 1 s; Finder came to the front at 1.7 s; the agent
        // typed on at 1.8 s, before Agent Screen weighed the activation.
        let mut inputs = Inputs::new();
        note(&mut inputs, FINDER, 1_000, USERS);
        note(&mut inputs, FINDER, 1_800, WITH_SEARCH);
        assert_eq!(inputs.before(FINDER, ms(1_700)), Some((ms(1_000), USERS)));
        assert_eq!(
            inputs.before(FINDER, ms(3_900)),
            Some((ms(1_000), USERS)),
            "the first input of the last INPUT_AFTER"
        );
        assert_eq!(inputs.before(FINDER, ms(999)), None, "none before it");
        assert_eq!(inputs.before(STICKIES, ms(1_700)), None, "only that app");
    }

    #[test]
    fn a_list_taken_after_the_window_opened_doesnt_hide_it() {
        // The agent typed at 0 s; Command-F at 2.5 s opened the search
        // window; a key at 3.1 s needed a new list, which holds it; Finder
        // came to the front at 3.2 s.
        let mut inputs = Inputs::new();
        note(&mut inputs, FINDER, 0, USERS);
        assert!(!inputs.needs_list(FINDER, ms(2_500)));
        note(&mut inputs, FINDER, 2_500, WITH_SEARCH);
        assert!(inputs.needs_list(FINDER, ms(3_100)));
        note(&mut inputs, FINDER, 3_100, WITH_SEARCH);
        assert_eq!(
            inputs.before(FINDER, ms(3_200)),
            Some((ms(2_500), USERS)),
            "the list from before Command-F"
        );
        assert_eq!(
            inputs.before(FINDER, ms(6_000)),
            Some((ms(3_100), WITH_SEARCH)),
            "a later activation weighs the later list"
        );
    }

    #[test]
    fn a_fast_run_of_inputs_keeps_one_entry_per_spacing() {
        let mut inputs = Inputs::new();
        inputs.note(FINDER, ms(0), Some(USERS));
        for at in (5..1_000).step_by(5) {
            inputs.note(FINDER, ms(at), None);
        }
        // One entry per 50 ms, the run's first still the one weighed.
        assert_eq!(inputs.inputs.len(), 20);
        assert_eq!(inputs.before(FINDER, ms(1_100)), Some((ms(0), USERS)));
    }

    #[test]
    fn inputs_stay_known_input_kept_and_no_longer() {
        let mut inputs = Inputs::new();
        note(&mut inputs, FINDER, 0, USERS);
        note(&mut inputs, STICKIES, 9_000, USERS);
        assert_eq!(inputs.before(FINDER, ms(3_000)), Some((ms(0), USERS)));
        assert_eq!(inputs.before(FINDER, ms(3_001)), None, "past INPUT_AFTER");
        note(&mut inputs, STICKIES, 12_500, USERS);
        assert_eq!(inputs.inputs.len(), 2, "Finder's input dropped");
        assert_eq!(inputs.lists.len(), 3, "its list may still be read");
        note(&mut inputs, STICKIES, 30_000, USERS);
        assert_eq!(inputs.inputs.len(), 1);
        assert_eq!(inputs.lists.len(), 1);
    }

    #[test]
    fn keys_while_the_give_back_is_weighed_count_for_the_users_app() {
        // Finder came to the front at 1.7 s after the agent's key at 1 s.
        // The span opens as the activation is weighed: the windows' look
        // takes up to FOCUS_SETTLES, and the user's keys meanwhile went to
        // Finder only because it was in front.
        let mut taken: Taken<Duration> = Taken::new();
        taken.begin(FINDER, STICKIES, ms(1_000));
        assert_eq!(taken.meant(FINDER, ms(1_900)), Some(STICKIES));
        // No window shows the agent's key brought it: Finder stays, and the
        // keys were the user's for Finder.
        taken.cancel(FINDER, ms(1_000));
        assert_eq!(taken.meant(FINDER, ms(1_900)), None);
        // A give-back that ran keeps its span.
        taken.begin(FINDER, STICKIES, ms(5_000));
        taken.end(FINDER, ms(5_300));
        taken.cancel(FINDER, ms(5_000));
        assert_eq!(taken.meant(FINDER, ms(5_100)), Some(STICKIES));
    }

    #[test]
    fn keys_while_the_app_held_the_front_were_meant_for_the_users_app() {
        let mut taken: Taken<Duration> = Taken::new();
        taken.begin(FINDER, STICKIES, ms(1_000));
        assert_eq!(taken.meant(FINDER, ms(999)), None, "before it came");
        assert_eq!(taken.meant(FINDER, ms(1_050)), Some(STICKIES));
        assert_eq!(
            taken.meant(FINDER, ms(5_000)),
            Some(STICKIES),
            "while the give-back runs"
        );
        assert_eq!(taken.meant(STICKIES, ms(1_050)), None, "only that app");
        taken.end(FINDER, ms(1_100));
        assert_eq!(taken.meant(FINDER, ms(1_600)), Some(STICKIES), "KEYS_LAG");
        assert_eq!(
            taken.meant(FINDER, ms(1_601)),
            None,
            "the user's own key to Finder after it"
        );
    }

    #[test]
    fn spans_stay_known_while_the_watch_may_read_presses_and_no_longer() {
        let mut taken: Taken<Duration> = Taken::new();
        taken.begin(FINDER, STICKIES, ms(1_000));
        taken.end(FINDER, ms(1_100));
        taken.begin(FINDER, STICKIES, ms(30_000));
        assert_eq!(taken.meant(FINDER, ms(1_050)), Some(STICKIES));
        taken.end(FINDER, ms(30_100));
        taken.begin(STICKIES, FINDER, ms(70_000));
        assert_eq!(taken.meant(FINDER, ms(1_050)), None, "dropped after KEEP");
        assert_eq!(taken.meant(FINDER, ms(30_050)), Some(STICKIES));
        assert_eq!(taken.held.len(), 2);
    }
}
