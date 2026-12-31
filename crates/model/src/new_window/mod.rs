//! Whose a new window of an app an Agent Session started is (ADR 0007).
//! The catch decides as macOS reports the window. The launch's watch
//! decides, from the same facts, a window of an app the display started
//! cold that the catch couldn't: one an app makes while its main thread is
//! too busy to answer Accessibility, as `WeCom`'s main window is, or before
//! the app takes observers.

use crate::host::Instant;
#[cfg(not(test))]
use crate::prelude::*;
use core::time::Duration;
use rustc_hash::{FxHashMap, FxHashSet};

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
    pub fn from(driven: bool, others: bool, user: bool, only_on: impl FnOnce() -> bool) -> Self {
        let agent = driven && !others;
        Self {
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
    #[must_use]
    pub fn with_user_now(self, user: bool) -> Self {
        Self {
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
        Self {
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
    T: Copy + Ord + core::ops::Add<Duration, Output = T>,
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
    /// An `AXWindow`, as the catch takes.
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

/// The app's answer for its `AXWindows`.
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

/// What the window is, from the app's answer for its `AXWindows`.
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
    /// user's, and the watch ends. Or the cold start is over while the app
    /// is visible, with no window waiting.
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
    /// The cold start ended while the app is hidden with no confirmed
    /// placement, or a hidden app's window is still undescribed at its
    /// deadline. None of its windows is the user's: try one recovery.
    Recover,
    /// Past `RESOLVE_BY`: leave the windows still waiting where they are,
    /// and tell the agent. A hidden app with no confirmed placement takes
    /// `Recover` instead.
    GiveUp,
}

/// What is known at the start of a watch tick.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts known at one watch tick"
)]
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
    /// back, left it undecided, or hid the app after a confirmed placement.
    pub theirs: bool,
    /// Windows wait for the app to say what they are.
    pub waiting: bool,
}

pub fn step(t: Tick) -> Step {
    let past = t.elapsed >= COLD_START;
    if !t.started {
        Step::Stop
    } else if t.elapsed >= RESOLVE_BY {
        if t.hidden && !t.theirs {
            Step::Recover
        } else if t.waiting {
            Step::GiveUp
        } else {
            Step::Stop
        }
    } else if past && !t.waiting {
        if t.hidden && !t.theirs {
            Step::Recover
        } else {
            Step::Stop
        }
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

/// The readings stop this close to the deadline: one planned later would
/// end past it.
pub const LAST_READ_GAP: Duration = Duration::from_millis(1);

/// How long after the deadline an action's last look comes: a window seen
/// just in time has finished showing by then.
pub const LAST_LOOK_AFTER: Duration = Duration::from_millis(250);

/// One agent action's looks for the windows it opened (#342). Only a
/// window seen by `ACTION_WINDOW` after the action may be adopted: one
/// that first shows later may be the user's, whatever opened it. The
/// action's start names it: a newer action on the display supersedes it.
///
/// The looks run on the main thread, after a settle that may itself wait
/// 3 s, and a display change keeps that thread busy for up to a second
/// and makes an app show its window late. So the window ids are also read
/// off the main thread from the action through the whole `ACTION_WINDOW`
/// (`next_reading`), each reading dated where it is read: a look that
/// comes late still knows what showed in time.
#[derive(Clone, Debug)]
pub struct LateScan {
    acted: Instant,
    carried: FxHashMap<u32, Instant>,
    before: FxHashSet<u32>,
    seen: FxHashSet<u32>,
    decided: FxHashSet<u32>,
    moving: FxHashSet<u32>,
    last_look: bool,
}

impl LateScan {
    /// `before`: the window ids that existed as the action started.
    pub fn new(acted: Instant, before: impl IntoIterator<Item = u32>) -> Self {
        Self {
            acted,
            carried: FxHashMap::default(),
            before: before.into_iter().collect(),
            seen: FxHashSet::default(),
            decided: FxHashSet::default(),
            moving: FxHashSet::default(),
            last_look: false,
        }
    }

    /// This scan, for an action that follows `last`'s: a window an earlier
    /// action may have opened and no look has decided is still the agent's
    /// to adopt, though it was there as this action started. A batch's next
    /// action can start that soon. Each window counts from its own action
    /// (`since`) and keeps that action's deadline. It is carried up to when
    /// that action's last look would have come, which this one replaces. One
    /// `last` was still moving is carried whenever this action starts, since
    /// that stops the move.
    #[must_use]
    pub fn following(mut self, last: &Self) -> Self {
        let moving = last.moving.iter().copied();
        let open = last.undecided(self.before.iter().copied());
        for id in open.into_iter().chain(moving) {
            let since = last.since(id);
            if last.moving.contains(&id) || self.acted <= since + ACTION_WINDOW + LAST_LOOK_AFTER {
                self.before.remove(&id);
                self.carried.insert(id, since);
                if last.seen.contains(&id) {
                    self.seen.insert(id);
                }
            }
        }
        self
    }

    /// When the action started.
    pub fn acted(&self) -> Instant {
        self.acted
    }

    /// When the first action started that may have opened window `id`: the
    /// user's presses count from before it (`adopts`).
    pub fn since(&self, id: u32) -> Instant {
        self.carried.get(&id).copied().unwrap_or(self.acted)
    }

    /// The last instant a window may first be seen at and still be the
    /// action's.
    pub fn deadline(&self) -> Instant {
        self.acted + ACTION_WINDOW
    }

    /// The window ids read at `at`: each kept only by its deadline. `at` is
    /// taken on the thread that read the ids, right after them, so a busy
    /// main thread can't date a reading later than it was.
    pub fn observe(&mut self, at: Instant, ids: impl IntoIterator<Item = u32>) {
        for id in ids {
            if at <= self.since(id) + ACTION_WINDOW {
                self.seen.insert(id);
            }
        }
    }

    /// When to read the window ids again after a reading that ended at
    /// `now`: every `READ_EVERY`, and every `LAST_READ_EVERY` in the
    /// `LAST_STRETCH`. A timer wakes late and a reading takes time, so a
    /// reading planned a whole step on can end past the deadline, where
    /// it is dropped. So no reading is planned further on than half the
    /// time left: one that came late leaves time for another, down to
    /// `LAST_READ_GAP` before the deadline. None from there on.
    pub fn next_reading(&self, now: Instant) -> Option<Instant> {
        let left = self.deadline().checked_duration_since(now)?;
        if left > LAST_STRETCH {
            return Some(now + READ_EVERY.min(left.saturating_sub(LAST_STRETCH)));
        }
        (left >= LAST_READ_GAP).then(|| now + LAST_READ_EVERY.min(left / 2))
    }

    /// When the action's last look comes, asked after a look that began
    /// at `looked`: `LAST_LOOK_AFTER` past the deadline. Once per action:
    /// None when the agent settles again after the same action, and when
    /// that look already came so late.
    pub fn last_look(&mut self, looked: Instant) -> Option<Instant> {
        let at = self.deadline() + LAST_LOOK_AFTER;
        (looked < at && !core::mem::replace(&mut self.last_look, true)).then_some(at)
    }

    /// Whether the action may have opened window `id`: it wasn't there
    /// before, and was seen by the deadline.
    pub fn may_have_opened(&self, id: u32) -> bool {
        self.seen.contains(&id) && !self.before.contains(&id)
    }

    /// Whether a look may adopt window `id`.
    pub fn may_adopt(&self, id: u32) -> bool {
        self.may_have_opened(id) && !self.decided.contains(&id)
    }

    /// Of the windows `shown`, those made since the action that no look
    /// has decided, whether seen by the deadline or not.
    pub fn undecided(&self, shown: impl IntoIterator<Item = u32>) -> Vec<u32> {
        let known = |id: &u32| self.before.contains(id) || self.decided.contains(id);
        shown.into_iter().filter(|id| !known(id)).collect()
    }

    /// A look decided these windows, so the action's later looks pass
    /// them by.
    pub fn decide(&mut self, ids: impl IntoIterator<Item = u32>) {
        self.decided.extend(ids);
    }

    /// A look decided to move these windows to the display, one by one.
    pub fn start_moving(&mut self, ids: impl IntoIterator<Item = u32> + Clone) {
        self.decide(ids.clone());
        self.moving.extend(ids);
    }

    /// The move of window `id` is over, whether it came or not.
    pub fn stop_moving(&mut self, id: u32) {
        self.moving.remove(&id);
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

pub mod asked;
pub mod caught;
pub mod made;
#[cfg(test)]
mod tests;
