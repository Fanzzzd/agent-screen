//! Whose a new window of an app an Agent Session started is (ADR 0007).
//! The catch decides as macOS reports the window. The launch's watch
//! decides, from the same facts, a window of an app the display started
//! cold that the catch couldn't: one an app makes while its main thread is
//! too busy to answer Accessibility, as WeCom's main window is, or before
//! the app takes observers.

use std::collections::HashSet;
use std::time::{Duration, Instant};

/// How long after an action a new window counts as its result.
pub const ACTION_WINDOW: Duration = Duration::from_secs(3);

/// How long a cold start counts as driving the display, for that app
/// alone, whether `launch_app` has answered with a window or not: a slow
/// app shows its first window late, and one with a loading window shows
/// its main window seconds after.
pub const COLD_START: Duration = Duration::from_secs(30);

/// How long after the launch the watch keeps waiting for a busy app to
/// say what a window it saw in the cold start is. A window still
/// unanswered then is left where it is, and the agent is told.
pub const RESOLVE_BY: Duration = Duration::from_secs(60);

/// What is known as a new window of the app appears.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Seen {
    /// The display was driven in the last `ACTION_WINDOW`, by its agent or
    /// through its Viewer, or started this app cold in the last
    /// `COLD_START`; and no other display that shows the app was driven
    /// meanwhile.
    pub agent: bool,
    /// The user pressed something in the last `ACTION_WINDOW` that could
    /// make the app open a window: a key or click in it, or in Finder, the
    /// Dock or a launcher.
    pub user: bool,
    /// None of the app's other windows is off the display, so the user
    /// isn't using it.
    pub only_here: bool,
}

/// Whose a new window is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Owner {
    Agent,
    User,
    /// Both acted, or neither while the app has a window elsewhere: the
    /// window stays where it opened, for the agent to place if it's its own.
    Unknown,
}

impl Seen {
    /// The facts from what the catch reads. `driven`: this display was
    /// driven in the last `ACTION_WINDOW`, or started the app cold in the
    /// last `COLD_START`. `others`: another display's session may have
    /// made the window (`another_may_have_made`), so neither this
    /// display's action nor the app being on it alone makes it this
    /// display's. `only_on`: every other window of the app is on this
    /// display.
    pub fn from(driven: bool, others: bool, user: bool, only_on: impl FnOnce() -> bool) -> Seen {
        let agent = driven && !others;
        Seen {
            agent,
            user,
            only_here: !agent && !user && !others && only_on(),
        }
    }

    pub fn owner(self) -> Owner {
        match (self.agent, self.user) {
            (true, false) => Owner::Agent,
            (false, true) => Owner::User,
            // A window the app makes by itself while nobody acted, as a VM
            // viewer does when its guest reboots (#46).
            (false, false) if self.only_here => Owner::Agent,
            _ => Owner::Unknown,
        }
    }

    /// Whether this window ends the cold start's 30 s for its app: the
    /// user acted as it opened, in the app or in Finder, the Dock or a
    /// launcher, which open apps' windows (`user`), so they may use it too.
    /// Its later windows count as the agent's only right after the agent
    /// acts, as any app's do, or the link they click in Mail would open on
    /// the Agent Display.
    pub fn ends_cold_start(self) -> bool {
        self.user
    }

    /// The facts from when a window first showed, with whether the user
    /// has acted since: a window they clicked into while the app was too
    /// busy to describe it isn't the agent's.
    pub fn with_user_now(self, user: bool) -> Seen {
        Seen {
            user: self.user || user,
            ..self
        }
    }
}

/// Another Agent Display driven in the last `ACTION_WINDOW`, as a new
/// window of the app appears.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Other {
    /// It drove this app itself: it is launching it, or started it cold.
    pub for_app: bool,
    /// It shows a window of the app.
    pub shows_app: bool,
}

/// Whether another display's session may have made the new window, so it
/// isn't this display's for sure. A display launching the app counts
/// before its window shows: the window it asked for opens on the user's
/// screen, where this display's watch can see it before that launch's
/// catch moves it.
pub fn another_may_have_made(others: &[Other]) -> bool {
    others.iter().any(|o| o.for_app || o.shows_app)
}

/// How long, at most, a launch of a running app marks its display as
/// driving the app (`Other::for_app`), counted from when the mark was last
/// held anew: from the launch call, then from the start of its watch for
/// a late document. The mark lasts while either runs, as a large document
/// may open late, but no longer than another display's cold-start watch,
/// which it guards against.
pub const LAUNCH_MARK_MAX: Duration = COLD_START;

/// The launches of running apps that mark their display as driving the
/// app, one entry per launch. `K` names the display and app. A key stays
/// marked while any of its launches holds a mark: two launches from one
/// display of the same app each hold their own, and the first to end
/// leaves the other's.
#[derive(Clone, Debug)]
pub struct LaunchMarks<K, T> {
    held: Vec<(u64, K, T)>,
    next: u64,
}

impl<K, T> Default for LaunchMarks<K, T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K, T> LaunchMarks<K, T> {
    pub const fn new() -> Self {
        LaunchMarks {
            held: Vec::new(),
            next: 0,
        }
    }

    /// End the launch's mark, if it still holds one.
    pub fn release(&mut self, launch: u64) {
        self.held.retain(|(id, _, _)| *id != launch);
    }
}

impl<K, T> LaunchMarks<K, T>
where
    K: Copy + PartialEq,
    T: Copy + Ord + std::ops::Add<Duration, Output = T>,
{
    /// Mark `key` for a launch beginning at `now`, until it is released or
    /// `LAUNCH_MARK_MAX` passes. Returns the launch's id.
    pub fn hold(&mut self, key: K, now: T) -> u64 {
        let id = self.next;
        self.next += 1;
        self.held.push((id, key, now + LAUNCH_MARK_MAX));
        id
    }

    /// Hold the launch's mark `LAUNCH_MARK_MAX` from `now`, as its watch
    /// for a late document begins, after the launch call's own wait, which
    /// a busy app can stretch past the mark's first span. Returns when the
    /// mark now ends, or None for a mark the launch no longer holds: one
    /// released, or ended as the user used the app.
    pub fn renew(&mut self, launch: u64, now: T) -> Option<T> {
        let at = self.held.iter_mut().find(|(id, _, _)| *id == launch)?;
        at.2 = at.2.max(now + LAUNCH_MARK_MAX);
        Some(at.2)
    }

    /// Whether `key` is marked at `now`.
    pub fn marks(&self, key: K, now: T) -> bool {
        self.held
            .iter()
            .any(|(_, k, until)| *k == key && *until > now)
    }

    /// The keys marked at `now`, each once.
    pub fn marked(&self, now: T) -> Vec<K> {
        let mut keys: Vec<K> = Vec::new();
        for (_, k, until) in &self.held {
            if *until > now && !keys.contains(k) {
                keys.push(*k);
            }
        }
        keys
    }

    /// End every launch's mark for `key`, as the user uses the app too.
    pub fn end(&mut self, key: K) {
        self.held.retain(|(_, k, _)| *k != key);
    }
}

/// Where a new window is when the launch's watch finds it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum On {
    /// The display that started the app.
    ThisDisplay,
    /// Another Agent Display, which holds it.
    OtherDisplay,
    /// The user's screen.
    Elsewhere,
}

/// What the launch's watch does with a new window of an app the display
/// started cold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Watch {
    /// On another Agent Display, decided by the catch, or of an app the
    /// user took back: nothing to do.
    Leave,
    /// On the display already, as the catch put it: settle it there, as
    /// `launch_app` does its window.
    Record,
    /// The agent's: onto the display.
    Place,
    /// The user's: nothing moves it later.
    Theirs,
    /// Nobody's for sure: it stays, and the agent's next screenshot names it.
    Undecided,
    /// The app doesn't answer what the window is yet: look again on the
    /// next tick, with the facts from when it first showed.
    Later,
}

/// What Accessibility says a new window is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// An AXWindow, as the catch takes.
    Window,
    /// A sheet, a panel the app doesn't list, or anything else the catch
    /// leaves where the app puts it.
    Other,
    /// The app didn't answer in time, as one too busy building the window
    /// doesn't: ask again.
    Unanswered,
    /// The app answered with an error, and asking again won't help.
    Unreadable,
}

/// The app's answer for its AXWindows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Listing<'a> {
    /// No answer within the messaging timeout (kAXErrorCannotComplete).
    TimedOut,
    /// Another error, such as an app that doesn't implement Accessibility.
    Failed,
    /// The window's role if the list holds it, `None` for the role when
    /// the app didn't answer for that.
    Answered(Option<Option<&'a str>>),
}

/// What the window is, from the app's answer for its AXWindows.
pub fn role(listing: Listing) -> Role {
    match listing {
        Listing::TimedOut | Listing::Answered(Some(None)) => Role::Unanswered,
        Listing::Failed => Role::Unreadable,
        // An app that answers and doesn't list it: a sheet, or a window it
        // keeps out of its list.
        Listing::Answered(None) => Role::Other,
        Listing::Answered(Some(Some("AXWindow"))) => Role::Window,
        Listing::Answered(Some(Some(_))) => Role::Other,
    }
}

/// `decided`: the catch left the window to the user or left it undecided,
/// or the user took the app back.
pub fn watch(on: On, decided: bool, role: Role, seen: Seen) -> Watch {
    match (on, decided, role) {
        (_, true, _)
        | (On::OtherDisplay, ..)
        | (_, _, Role::Other)
        | (On::ThisDisplay, _, Role::Unreadable) => Watch::Leave,
        // It can't be moved, and may be anything: the agent is told.
        (On::Elsewhere, false, Role::Unreadable) => Watch::Undecided,
        (_, false, Role::Unanswered) => Watch::Later,
        (On::ThisDisplay, false, Role::Window) => Watch::Record,
        (On::Elsewhere, false, Role::Window) => match seen.owner() {
            Owner::Agent => Watch::Place,
            Owner::User => Watch::Theirs,
            Owner::Unknown => Watch::Undecided,
        },
    }
}

/// What the launch's watch does at the start of a tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// The display ended, or the app is no longer one it started, as once
    /// the user takes a window of it back: every window of the app is the
    /// user's, and the watch ends. Or the cold start is over, with no
    /// window waiting.
    Stop,
    /// The app finished starting hidden, as an Electron development build
    /// does after the launch showed it, so its windows are listed nowhere:
    /// move them onto the display and show it.
    ShowHidden,
    /// Hidden after it showed a window, as by the user's Command-H, or
    /// with a window the user made: that window may be theirs, so nothing
    /// moves.
    Skip,
    /// Look for new windows, and at those waiting.
    Look,
    /// Past the cold start: look only at the windows still waiting for
    /// the app to say what they are.
    Resolve,
    /// Past `RESOLVE_BY`: leave the windows still waiting where they are,
    /// and tell the agent.
    GiveUp,
}

/// What is known at the start of a watch tick.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tick {
    /// Since the launch.
    pub elapsed: Duration,
    /// The display takes windows and still counts the app as one it
    /// started.
    pub started: bool,
    pub hidden: bool,
    /// `launch_app` answered with a window of the app, or the watch has
    /// seen one.
    pub shown: bool,
    /// A window of the hidden app is the user's: they made it, took it
    /// back, or it was left with them undecided.
    pub theirs: bool,
    /// Windows wait for the app to say what they are.
    pub waiting: bool,
}

pub fn step(t: Tick) -> Step {
    let past = t.elapsed >= COLD_START;
    if !t.started {
        Step::Stop
    } else if t.elapsed >= RESOLVE_BY {
        if t.waiting { Step::GiveUp } else { Step::Stop }
    } else if past && !t.waiting {
        Step::Stop
    } else if t.hidden {
        if t.shown || t.theirs || past {
            Step::Skip
        } else {
            Step::ShowHidden
        }
    } else if past {
        Step::Resolve
    } else {
        Step::Look
    }
}

/// Whether the watch's tick `tick`, one per 150 ms, tries again for a
/// catch on an app that has none. Asking a busy app can hold the catch
/// thread, which every display's catches share, for 1 s, so the tries
/// thin out: about 1, 2, 4, 8 and 17 s in.
pub fn retries_catch(tick: u32) -> bool {
    tick == 0 || tick.is_multiple_of(7) && (tick / 7).is_power_of_two()
}

/// Whether a window an agent action may have opened goes to the agent's
/// display (#342). `acted` is when the action started, `look` when the
/// look that found the window began, and `presses` when each of the
/// user's presses came that could make the window: a key or click in the
/// app, or in Finder, the Dock or a launcher. All three are instants of
/// one clock, so a slow lookup between them can't shift one against the
/// other. A press from `ACTION_WINDOW` before the action through the
/// look leaves the window where it opened: the user's Command-N just
/// before or after the action makes a window that shows 2.9 s later
/// ambiguous.
pub fn adopts(acted: Instant, look: Instant, presses: &[Instant]) -> bool {
    let from = [acted, look]
        .iter()
        .map(|at| at.checked_sub(ACTION_WINDOW).unwrap_or(*at))
        .min()
        .unwrap_or(acted);
    !presses.iter().any(|&at| at >= from)
}

/// How often an action's window ids are read between its looks, until
/// the last `LAST_STRETCH` before its deadline.
pub const READ_EVERY: Duration = Duration::from_millis(100);

/// The end of an action's `ACTION_WINDOW`, where its window ids are read
/// every `LAST_READ_EVERY`: a window that shows just inside the 3 s is
/// read in time, and one that shows just past them never is.
pub const LAST_STRETCH: Duration = Duration::from_millis(100);

/// How often the window ids are read in the `LAST_STRETCH`.
pub const LAST_READ_EVERY: Duration = Duration::from_millis(10);

/// One agent action's looks for the windows it opened (#342). Only a
/// window seen by `ACTION_WINDOW` after the action may be adopted: one
/// that first shows later may be the user's, whatever opened it. The
/// action's start names it: a newer action on the display supersedes it.
///
/// The looks run on the main thread, which a display change keeps busy
/// for up to a second, and an app shows its window late then too. So the
/// window ids are also read off the main thread through the whole
/// `ACTION_WINDOW` (`next_reading`), each reading dated where it is read:
/// a look that comes late still knows what showed in time.
#[derive(Clone, Debug)]
pub struct LateScan {
    acted: Instant,
    seen: HashSet<u32>,
    reading: bool,
}

impl LateScan {
    pub fn new(acted: Instant) -> Self {
        Self {
            acted,
            seen: HashSet::new(),
            reading: false,
        }
    }

    /// When the action started.
    pub fn acted(&self) -> Instant {
        self.acted
    }

    /// The last instant a window may first be seen at and still be the
    /// action's.
    pub fn deadline(&self) -> Instant {
        self.acted + ACTION_WINDOW
    }

    /// The window ids read at `at`: kept only by the deadline. `at` is
    /// taken on the thread that read the ids, right after them, so a busy
    /// main thread can't date a reading later than it was.
    pub fn observe(&mut self, at: Instant, ids: impl IntoIterator<Item = u32>) {
        if at <= self.deadline() {
            self.seen.extend(ids);
        }
    }

    /// Start the action's readings off the main thread at `now`: true the
    /// first time. False once they run, as when the agent settles twice
    /// after one action, and past the deadline, when no reading counts.
    pub fn begin_readings(&mut self, now: Instant) -> bool {
        now <= self.deadline() && !std::mem::replace(&mut self.reading, true)
    }

    /// When to read the window ids again after a reading that ended at
    /// `now`: every `READ_EVERY`, and every `LAST_READ_EVERY` in the
    /// `LAST_STRETCH`. None once the next reading would come past the
    /// deadline, where it would be dropped.
    pub fn next_reading(&self, now: Instant) -> Option<Instant> {
        let deadline = self.deadline();
        let stretch = deadline.checked_sub(LAST_STRETCH).unwrap_or(self.acted);
        let next = if now >= stretch {
            now + LAST_READ_EVERY
        } else {
            (now + READ_EVERY).min(stretch)
        };
        (next <= deadline).then_some(next)
    }

    /// Take in what the same action's readings off the main thread saw by
    /// the deadline. Another action's readings add nothing.
    pub fn absorb(&mut self, readings: &LateScan) {
        if readings.acted == self.acted {
            self.seen.extend(&readings.seen);
        }
    }

    /// Whether a look may adopt window `id`: it was seen by the deadline.
    pub fn may_adopt(&self, id: u32) -> bool {
        self.seen.contains(&id)
    }

    /// Whether this scan's action is still the display's latest, which
    /// started at `latest`: checked before each claim and move.
    pub fn current(&self, latest: Option<Instant>) -> bool {
        latest == Some(self.acted)
    }
}

/// Which window a placing follows once the one it places has closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Follow {
    /// Another new window of the app, as Pages' document after its import
    /// window closes: the agent launched or opened the app's file.
    App,
    /// Only this window: a late window adopted after an action (#342). An
    /// older window of the same app may be the user's document.
    Exact,
}

/// What a placing does after a look at its window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Next<T> {
    /// Keep placing the same window.
    Keep,
    /// Place this other window of the app instead.
    Switch(T),
    /// The window closed and nothing takes its place: stop.
    Stop,
}

/// The step after a look: `closed` says the window placed is gone, and
/// `other` is the app's newest window no display has.
pub fn next<T>(follow: Follow, closed: bool, other: Option<T>) -> Next<T> {
    match (closed, follow, other) {
        (false, _, _) => Next::Keep,
        (true, Follow::Exact, _) => Next::Stop,
        (true, Follow::App, Some(other)) => Next::Switch(other),
        (true, Follow::App, None) => Next::Keep,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_late_look_adopts_only_windows_seen_by_the_deadline() {
        let acted = Instant::now();
        let at = |ms: u64| acted + Duration::from_millis(ms);
        let mut scan = LateScan::new(acted);
        scan.observe(at(900), [5]);
        scan.observe(at(2900), [5, 6]);
        // First shown at 3.1 s, after ADR 0007's 3 s: the user's to keep,
        // though the look at 3.25 s finds it.
        scan.observe(at(3100), [5, 6, 7]);
        assert!(scan.may_adopt(5) && scan.may_adopt(6));
        assert!(!scan.may_adopt(7));
        assert!(!LateScan::new(acted).may_adopt(5));
    }

    /// The readings of an action that settled `from` ms after it, with
    /// `shown` saying which ids are on screen at each: when each was made.
    fn read_through(
        scan: &mut LateScan,
        from: u64,
        shown: impl Fn(Duration) -> Vec<u32>,
    ) -> Vec<Duration> {
        let acted = scan.acted();
        let mut at = acted + Duration::from_millis(from);
        let mut made = Vec::new();
        loop {
            scan.observe(at, shown(at - acted));
            made.push(at - acted);
            match scan.next_reading(at) {
                Some(next) => at = next,
                None => return made,
            }
        }
    }

    #[test]
    fn the_ids_are_read_through_the_action_window_and_closely_as_it_ends() {
        let mut scan = LateScan::new(Instant::now());
        let made = read_through(&mut scan, 620, |_| vec![]);
        let ms: Vec<u128> = made.iter().map(Duration::as_millis).collect();
        assert_eq!(ms[..3], [620, 720, 820]);
        // Never more than READ_EVERY apart, so a stall can lose only the
        // readings that fall inside it.
        assert!(made.windows(2).all(|w| w[1] - w[0] <= READ_EVERY));
        // The last stretch starts on time and is read every 10 ms, up to
        // the deadline itself and never past it.
        let last: Vec<u128> = ms.iter().copied().filter(|&t| t >= 2900).collect();
        assert_eq!(last, (0..=10).map(|i| 2900 + 10 * i).collect::<Vec<u128>>());
        assert_eq!(scan.next_reading(scan.deadline()), None);
        assert_eq!(
            scan.next_reading(scan.deadline() + Duration::from_millis(400)),
            None,
            "a reading that returned late, as while WindowServer changes the displays, is the last"
        );
    }

    #[test]
    fn a_window_shown_late_in_the_3_s_is_the_agents_and_one_after_them_is_not() {
        // A display change made the app show its child 2.95 s after the
        // click instead of 2 s: the one reading at 2.9 s missed it.
        let on_screen = |shows: u64| {
            move |at: Duration| {
                if at >= Duration::from_millis(shows) {
                    vec![5, 9]
                } else {
                    vec![5]
                }
            }
        };
        let mut scan = LateScan::new(Instant::now());
        read_through(&mut scan, 620, on_screen(2950));
        assert!(scan.may_adopt(9));
        let mut scan = LateScan::new(Instant::now());
        read_through(&mut scan, 620, on_screen(2995));
        assert!(scan.may_adopt(9));
        // ADR 0007's 3 s stay 3 s: a window first shown past them is
        // refused, though the look at 3.25 s finds it.
        let mut scan = LateScan::new(Instant::now());
        read_through(&mut scan, 620, on_screen(3005));
        scan.observe(scan.acted() + Duration::from_millis(3250), [5, 9]);
        assert!(!scan.may_adopt(9));
    }

    #[test]
    fn a_look_delayed_past_the_deadline_still_knows_what_showed_in_time() {
        let acted = Instant::now();
        let at = |ms: u64| acted + Duration::from_millis(ms);
        let mut scan = LateScan::new(acted);
        scan.observe(at(1900), [5]);
        // The child showed at 2.1 s. Another session's new display kept
        // the main thread busy from 2.5 s to 3.3 s, so its next look read
        // the ids only then: too late to count.
        scan.observe(at(3300), [5, 9]);
        assert!(!scan.may_adopt(9));
        // The readings off the main thread saw it at 2.2 s, and a window
        // that showed during the stall at 3.1 s only after the deadline.
        let mut readings = LateScan::new(acted);
        readings.observe(at(2200), [5, 9]);
        readings.observe(at(3100), [5, 9, 12]);
        scan.absorb(&readings);
        assert!(scan.may_adopt(9));
        assert!(!scan.may_adopt(12));
    }

    #[test]
    fn readings_start_once_per_action_and_count_for_their_own_action_only() {
        let acted = Instant::now();
        let at = |ms: u64| acted + Duration::from_millis(ms);
        let mut scan = LateScan::new(acted);
        assert!(scan.begin_readings(at(600)));
        // The agent settled again after the same action.
        assert!(!scan.begin_readings(at(1400)));
        // A settle that comes after the 3 s, as a screenshot much later:
        // nothing read now could count.
        assert!(!LateScan::new(acted).begin_readings(at(3200)));
        // Readings of the action before, still running as this one began.
        let mut older = LateScan::new(acted - Duration::from_millis(800));
        older.observe(acted + Duration::from_millis(100), [9]);
        scan.absorb(&older);
        assert!(!scan.may_adopt(9));
    }

    #[test]
    fn a_newer_action_supersedes_a_scan_before_it_moves_anything() {
        let acted = Instant::now();
        let scan = LateScan::new(acted);
        assert!(scan.current(Some(acted)));
        // The agent acted again during the press lookup: the older scan
        // claims and moves nothing.
        let newer = LateScan::new(acted + Duration::from_millis(1200));
        assert!(!scan.current(Some(newer.acted())));
        assert!(!scan.current(None));
    }

    #[test]
    fn an_adopted_window_that_closes_is_not_replaced_by_another_of_its_app() {
        // The late child closed while it moved: the user's older document
        // of the same app stays where it is.
        assert_eq!(next(Follow::Exact, true, Some(7)), Next::Stop);
        assert_eq!(next(Follow::Exact, true, None::<u32>), Next::Stop);
        assert_eq!(next(Follow::Exact, false, Some(7)), Next::Keep);
        // A launched app's import window gives way to its document.
        assert_eq!(next(Follow::App, true, Some(7)), Next::Switch(7));
        assert_eq!(next(Follow::App, false, Some(7)), Next::Keep);
        assert_eq!(next(Follow::App, true, None::<u32>), Next::Keep);
    }

    #[test]
    fn a_late_window_is_the_agents_only_with_no_press_since_its_action() {
        let acted = Instant::now();
        let at = |ms: u64| acted + Duration::from_millis(ms);
        let before = |ms: u64| acted - Duration::from_millis(ms);
        // The child window 2 s after the agent's click, found by the look
        // at 3.25 s: nobody pressed anything.
        assert!(adopts(acted, at(3250), &[]));
        // A press as the agent acted counts; one long before doesn't.
        assert!(
            !adopts(acted, at(3250), &[acted]),
            "pressed as the agent acted"
        );
        assert!(adopts(acted, at(3250), &[before(5750)]));
        // The user's Command-N 0.5 s before the click, their document at
        // 2.9 s: it stays with them.
        assert!(!adopts(acted, at(3250), &[before(500)]));
        assert!(!adopts(acted, at(3250), &[before(2900)]));
        assert!(adopts(acted, at(3250), &[before(3100)]));
        // The user's Command-N 0.2 s after the click: the window that
        // showed at 2 s may be theirs.
        assert!(!adopts(acted, at(3250), &[at(200)]));
        // A press in the 3 s before an early look counts too.
        assert!(!adopts(acted, at(800), &[before(1700)]));
        assert!(!adopts(acted, at(800), &[before(2700)]));
        assert!(adopts(acted, at(800), &[before(3500)]));
    }

    #[test]
    fn a_slow_lookup_does_not_move_a_press_before_the_action() {
        // The look began at 3.25 s; reading the presses took 2 s more. The
        // Command-N 0.2 s after the action is still after it, and a press
        // that came during the slow lookup counts too.
        let acted = Instant::now();
        let at = |ms: u64| acted + Duration::from_millis(ms);
        let look = at(3250);
        assert!(!adopts(acted, look, &[at(200)]));
        assert!(!adopts(acted, look, &[at(4500)]));
        // The verdict depends on the instants alone, not on when it's asked.
        std::thread::sleep(Duration::from_millis(5));
        assert!(!adopts(acted, look, &[at(200)]));
        assert!(adopts(acted, look, &[acted - Duration::from_millis(3500)]));
    }

    fn seen(agent: bool, user: bool, only_here: bool) -> Seen {
        Seen {
            agent,
            user,
            only_here,
        }
    }

    #[test]
    fn a_window_is_the_agents_only_when_the_user_did_nothing() {
        assert_eq!(seen(true, false, false).owner(), Owner::Agent);
        assert_eq!(seen(false, true, false).owner(), Owner::User);
        assert_eq!(seen(false, true, true).owner(), Owner::User);
        assert_eq!(
            seen(true, true, true).owner(),
            Owner::Unknown,
            "the user's own click may have made it"
        );
        assert_eq!(
            seen(false, false, false).owner(),
            Owner::Unknown,
            "a slow window, with others of the app on the user's screen, stays placeable"
        );
        assert_eq!(
            seen(false, false, true).owner(),
            Owner::Agent,
            "an app on the display alone makes a window by itself"
        );
    }

    #[test]
    fn another_display_launching_the_app_may_have_made_the_window() {
        let other = |for_app, shows_app| Other { for_app, shows_app };
        assert!(!another_may_have_made(&[]));
        assert!(
            !another_may_have_made(&[other(false, false)]),
            "a display driven in another app made no window of this one"
        );
        assert!(another_may_have_made(&[other(false, true)]));
        assert!(
            another_may_have_made(&[other(false, false), other(true, false)]),
            "two sessions launch the running app at once: the second's window shows on the user's screen before its display has any"
        );
        // The first display's cold start counts it as driven, and all the
        // app's windows are on it, yet the window is the other launch's.
        let racing = Seen::from(true, true, false, || true);
        assert_eq!(racing.owner(), Owner::Unknown);
        assert_eq!(
            watch(On::Elsewhere, false, Role::Window, racing),
            Watch::Undecided,
            "the watch leaves it for the other launch's catch"
        );
        assert_eq!(
            Seen::from(true, false, false, || true),
            seen(true, false, false)
        );
        assert_eq!(
            Seen::from(false, false, false, || true).owner(),
            Owner::Agent,
            "nobody acted and the app is on the display alone (#46)"
        );
    }

    #[test]
    fn a_document_another_display_opens_in_the_running_app_is_left_to_it() {
        // The first display started TextEdit cold and holds all its
        // windows; the second, with no TextEdit window yet, opens a file in
        // it. The document's window shows on the user's screen first.
        let opening = [Other {
            for_app: true,
            shows_app: false,
        }];
        let first = Seen::from(true, another_may_have_made(&opening), false, || true);
        assert_eq!(
            first.owner(),
            Owner::Unknown,
            "the first display's kept catch leaves it where it opened"
        );
        assert_eq!(
            watch(On::Elsewhere, false, Role::Window, first),
            Watch::Undecided,
            "and its cold-start watch doesn't place it"
        );
        // Without the second display's launch noted, the first display
        // took it.
        let unnoted = [Other {
            for_app: false,
            shows_app: false,
        }];
        assert_eq!(
            Seen::from(true, another_may_have_made(&unnoted), false, || true).owner(),
            Owner::Agent
        );
    }

    #[test]
    fn a_launch_marks_its_display_while_it_runs_up_to_the_cold_start() {
        let s = Duration::from_secs;
        let key = (1, 42);
        let mut marks = LaunchMarks::new();
        marks.hold(key, s(100));
        assert!(
            marks.marks(key, s(112)),
            "a large file that took 12 s, past ACTION_WINDOW, is still marked"
        );
        assert!(
            !marks.marks((2, 42), s(112)),
            "another display isn't marked"
        );
        assert!(!marks.marks((1, 7), s(112)), "nor another app");
        assert!(
            !marks.marks(key, s(100) + COLD_START),
            "a launch that never ends loses its mark at the cold start's end"
        );
        let launch = marks.hold(key, s(200));
        marks.release(launch);
        assert!(
            !marks.marks(key, s(201)),
            "the mark ends as the launch ends"
        );
        assert!(LAUNCH_MARK_MAX > ACTION_WINDOW);
    }

    #[test]
    fn two_launches_of_one_app_from_one_display_each_hold_the_mark() {
        let s = Duration::from_secs;
        let key = (1, 42);
        let mut marks = LaunchMarks::new();
        let older = marks.hold(key, s(100));
        let newer = marks.hold(key, s(105));
        assert_eq!(marks.marked(s(106)), vec![key], "one key, listed once");
        marks.release(older);
        assert!(
            marks.marks(key, s(110)),
            "the older watch ending leaves the newer one's document marked"
        );
        marks.release(newer);
        assert!(
            !marks.marks(key, s(110)),
            "the last one ending ends the mark"
        );
        assert!(marks.marked(s(110)).is_empty());
    }

    #[test]
    fn a_late_document_watch_holds_the_mark_from_its_own_start() {
        let s = Duration::from_secs;
        let key = (1, 42);
        let mut marks = LaunchMarks::new();
        let launch = marks.hold(key, s(100));
        // The launch call waited 10 s for the document before handing it
        // to the watch, which then waits up to its own 30 s.
        marks.renew(launch, s(110));
        assert!(
            marks.marks(key, s(100) + COLD_START + s(5)),
            "a document showing late in the watch is still this display's launch"
        );
        assert!(!marks.marks(key, s(110) + COLD_START));
        // A busy app took 40 s to answer before the watch began: the mark
        // lapsed meanwhile, and the watch holds it again.
        let slow = marks.hold(key, s(300));
        assert!(!marks.marks(key, s(340)));
        assert_eq!(marks.renew(slow, s(340)), Some(s(340) + COLD_START));
        assert!(marks.marks(key, s(365)), "the watch is protected again");
        marks.release(slow);
        assert_eq!(
            marks.renew(slow, s(366)),
            None,
            "a released mark stays ended"
        );
        // The user using the app ends its launches' marks for good.
        let launch = marks.hold(key, s(400));
        marks.end(key);
        assert!(!marks.marks(key, s(401)));
        assert_eq!(marks.renew(launch, s(402)), None);
        assert!(!marks.marks(key, s(402)));
    }

    #[test]
    fn a_cold_start_counts_past_the_action_window() {
        // WeCom's main window, 3.4 s after its loading window, which
        // launch_app had answered with, while it had no window elsewhere.
        assert_eq!(
            watch(On::Elsewhere, false, Role::Window, seen(true, false, true)),
            Watch::Place
        );
        // The same with a window of it on the user's screen.
        assert_eq!(
            watch(On::Elsewhere, false, Role::Window, seen(true, false, false)),
            Watch::Place
        );
    }

    #[test]
    fn the_watch_leaves_the_users_windows_to_them() {
        assert_eq!(
            watch(On::Elsewhere, false, Role::Window, seen(false, true, true)),
            Watch::Theirs,
            "a window the user opened in the app is theirs"
        );
        assert_eq!(
            watch(On::Elsewhere, false, Role::Window, seen(true, true, true)),
            Watch::Undecided,
            "a window that opens while both act is moved by no one"
        );
        assert_eq!(
            watch(
                On::Elsewhere,
                false,
                Role::Window,
                seen(false, false, false)
            ),
            Watch::Undecided
        );
    }

    #[test]
    fn the_watch_leaves_what_is_placed_or_decided() {
        let agents = seen(true, false, true);
        assert_eq!(
            watch(On::ThisDisplay, false, Role::Window, agents),
            Watch::Record,
            "caught already, recorded as launched"
        );
        assert_eq!(
            watch(On::OtherDisplay, false, Role::Window, agents),
            Watch::Leave
        );
        for on in [On::ThisDisplay, On::Elsewhere] {
            assert_eq!(
                watch(on, true, Role::Window, agents),
                Watch::Leave,
                "the catch decided it, or the user took the app back"
            );
        }
    }

    #[test]
    fn the_watch_settles_only_what_the_catch_would_take() {
        let agents = seen(true, false, true);
        for on in [On::ThisDisplay, On::Elsewhere] {
            assert_eq!(
                watch(on, false, Role::Other, agents),
                Watch::Leave,
                "a sheet or panel stays where the app puts it"
            );
            assert_eq!(
                watch(on, false, Role::Unanswered, agents),
                Watch::Later,
                "a busy app's window is decided once it answers"
            );
            assert_eq!(watch(on, true, Role::Unanswered, agents), Watch::Leave);
        }
        assert_eq!(
            watch(On::OtherDisplay, false, Role::Unanswered, agents),
            Watch::Leave
        );
    }

    #[test]
    fn the_user_acting_on_the_app_ends_its_cold_start() {
        assert!(
            seen(true, true, false).ends_cold_start(),
            "a window they opened from the Dock as the app started"
        );
        assert!(seen(false, true, true).ends_cold_start());
        assert!(!seen(true, false, true).ends_cold_start());
        assert!(!seen(false, false, true).ends_cold_start());
    }

    fn tick(elapsed: u64, hidden: bool, shown: bool) -> Tick {
        Tick {
            elapsed: Duration::from_secs(elapsed),
            started: true,
            hidden,
            shown,
            ..Tick::default()
        }
    }

    #[test]
    fn the_watch_moves_a_hidden_app_only_before_it_shows_a_window() {
        assert_eq!(step(tick(5, true, false)), Step::ShowHidden);
        assert_eq!(
            step(tick(5, true, true)),
            Step::Skip,
            "hidden by the user after a window showed, which may be theirs"
        );
        assert_eq!(
            step(Tick {
                theirs: true,
                ..tick(5, true, false)
            }),
            Step::Skip,
            "a window the user made, which the watch hadn't seen yet"
        );
        assert_eq!(step(tick(5, false, false)), Step::Look);
        assert_eq!(step(tick(5, false, true)), Step::Look);
        for hidden in [false, true] {
            for shown in [false, true] {
                for elapsed in [5, 40, 70] {
                    assert_eq!(
                        step(Tick {
                            started: false,
                            waiting: true,
                            ..tick(elapsed, hidden, shown)
                        }),
                        Step::Stop,
                        "taken back, or the display ended: all its windows are the user's"
                    );
                }
            }
        }
    }

    #[test]
    fn a_window_still_waiting_is_resolved_or_reported() {
        let waiting = |elapsed| Tick {
            waiting: true,
            ..tick(elapsed, false, true)
        };
        assert_eq!(step(tick(31, false, true)), Step::Stop);
        assert_eq!(
            step(waiting(31)),
            Step::Resolve,
            "past the cold start, a window seen in it is still decided"
        );
        assert_eq!(
            step(Tick {
                hidden: true,
                ..waiting(31)
            }),
            Step::Skip
        );
        assert_eq!(
            step(waiting(60)),
            Step::GiveUp,
            "left where it is, and named to the agent"
        );
        assert_eq!(step(tick(60, false, true)), Step::Stop);
    }

    #[test]
    fn a_window_the_app_doesnt_answer_for_is_unanswered() {
        assert_eq!(
            role(Listing::TimedOut),
            Role::Unanswered,
            "AXWindows timed out: not a sheet, a busy app's window"
        );
        assert_eq!(role(Listing::Answered(Some(None))), Role::Unanswered);
        assert_eq!(role(Listing::Failed), Role::Unreadable);
        assert_eq!(role(Listing::Answered(None)), Role::Other);
        assert_eq!(
            role(Listing::Answered(Some(Some("AXWindow")))),
            Role::Window
        );
        assert_eq!(role(Listing::Answered(Some(Some("AXSheet")))), Role::Other);
    }

    #[test]
    fn an_unreadable_window_is_reported_not_moved() {
        let agents = seen(true, false, true);
        assert_eq!(
            watch(On::Elsewhere, false, Role::Unreadable, agents),
            Watch::Undecided
        );
        assert_eq!(
            watch(On::ThisDisplay, false, Role::Unreadable, agents),
            Watch::Leave
        );
    }

    #[test]
    fn the_users_input_while_a_window_waits_counts() {
        let first = seen(true, false, true);
        assert_eq!(
            watch(
                On::Elsewhere,
                false,
                Role::Window,
                first.with_user_now(true)
            ),
            Watch::Undecided,
            "clicked into while the app was busy: not moved from under the pointer"
        );
        assert_eq!(first.with_user_now(false), first);
        let users = seen(false, true, false);
        assert_eq!(users.with_user_now(false), users);
    }

    #[test]
    fn retries_for_a_catch_thin_out() {
        let tries: Vec<u32> = (0..200).filter(|&t| retries_catch(t)).collect();
        assert_eq!(tries, [0, 7, 14, 28, 56, 112]);
    }
}
