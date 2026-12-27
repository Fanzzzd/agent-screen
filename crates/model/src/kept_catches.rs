//! The catches kept on the apps Agent Displays started, one an app, with
//! those whose app hasn't taken an observer yet: registering one waits on
//! the app, a quarter second or more for a busy one. A display that loses
//! the app meanwhile, or ends, takes that catch's say away as it does an
//! installed one's, and an app that goes on to another display takes it
//! along (#702).

use crate::model::DisplayId;
#[cfg(not(test))]
use crate::prelude::*;

/// One app's catch.
struct Kept<A, C> {
    token: u64,
    display: DisplayId,
    pid: i32,
    /// What the catch acts under, from before it is registered. Dropped
    /// with the entry, which ends it.
    authority: A,
    /// None while it registers.
    catch: Option<C>,
}

/// `A` is what a catch acts under, `C` the installed catch.
pub struct KeptCatches<A, C> {
    list: Vec<Kept<A, C>>,
    next: u64,
}

impl<A, C> Default for KeptCatches<A, C> {
    fn default() -> Self {
        Self {
            list: Vec::new(),
            next: 0,
        }
    }
}

impl<A, C> KeptCatches<A, C> {
    /// A catch of `pid` onto `display` registers from now on. The token
    /// installs it.
    pub fn expect(&mut self, display: DisplayId, pid: i32, authority: A) -> u64 {
        self.push(display, pid, authority, None)
    }

    /// Keep `catch`, installed already, in place of any other of its app.
    pub fn keep(&mut self, display: DisplayId, pid: i32, authority: A, catch: C) {
        self.push(display, pid, authority, Some(catch));
    }

    fn push(&mut self, display: DisplayId, pid: i32, authority: A, catch: Option<C>) -> u64 {
        self.forget_app(pid);
        self.next += 1;
        self.list.push(Kept {
            token: self.next,
            display,
            pid,
            authority,
            catch,
        });
        self.next
    }

    /// The catch `token` stands for registered, or couldn't (None). Gives
    /// it back when its app or display went meanwhile.
    pub fn install(&mut self, token: u64, catch: Option<C>) -> Option<C> {
        let Some(at) = self.list.iter().position(|k| k.token == token) else {
            return catch;
        };
        if catch.is_some() {
            self.list[at].catch = catch;
        } else {
            self.list.swap_remove(at);
        }
        None
    }

    /// Whether the app has a catch, or one that registers.
    pub fn has(&self, pid: i32) -> bool {
        self.list.iter().any(|k| k.pid == pid)
    }

    /// Whether the app's catch is installed.
    pub fn installed(&self, pid: i32) -> bool {
        self.of(pid).is_some()
    }

    /// The app's installed catch.
    pub fn of(&self, pid: i32) -> Option<&C> {
        self.list.iter().find(|k| k.pid == pid)?.catch.as_ref()
    }

    /// The installed catches onto `display`.
    pub fn on(&self, display: DisplayId) -> impl Iterator<Item = &C> {
        self.list
            .iter()
            .filter(move |k| k.display == display)
            .filter_map(|k| k.catch.as_ref())
    }

    /// The apps caught, or about to be, onto `display`.
    pub fn apps_on(&self, display: DisplayId) -> impl Iterator<Item = i32> {
        self.list
            .iter()
            .filter(move |k| k.display == display)
            .map(|k| k.pid)
    }

    /// What the catches of `pids` act under.
    pub fn authorities(&self, pids: &[i32]) -> impl Iterator<Item = &A> {
        self.list
            .iter()
            .filter(move |k| pids.contains(&k.pid))
            .map(|k| &k.authority)
    }

    /// The app is `to`'s now, with its catch: aim what this returns there.
    /// None when it has none, nor one that registers.
    pub fn hand_on(&mut self, pid: i32, to: DisplayId) -> Option<&A> {
        let kept = self.list.iter_mut().find(|k| k.pid == pid)?;
        kept.display = to;
        Some(&kept.authority)
    }

    /// `display` ended.
    pub fn forget_display(&mut self, display: DisplayId) {
        self.list.retain(|k| k.display != display);
    }

    /// The app is no display's any more.
    pub fn forget_app(&mut self, pid: i32) {
        self.list.retain(|k| k.pid != pid);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;

    /// The display a catch may move windows onto, None once it ended.
    #[derive(Clone)]
    struct Say(Rc<Cell<Option<DisplayId>>>);

    /// Ends the say with its entry.
    struct Hold(Say);

    impl Drop for Hold {
        fn drop(&mut self) {
            self.0.0.set(None);
        }
    }

    fn say(display: DisplayId) -> (Say, Hold) {
        let say = Say(Rc::new(Cell::new(Some(display))));
        (say.clone(), Hold(say))
    }

    #[test]
    fn a_catch_that_registers_is_revoked_with_its_display() {
        let mut kept = KeptCatches::default();
        let (may, hold) = say(7);
        let token = kept.expect(7, 5, hold);
        assert_eq!(kept.apps_on(7).collect::<Vec<_>>(), [5]);
        kept.forget_display(7);
        assert_eq!(may.0.get(), None);
        assert_eq!(kept.install(token, Some("late")), Some("late"));
        assert!(!kept.has(5));
    }

    #[test]
    fn a_catch_that_registers_is_revoked_with_its_app() {
        let mut kept = KeptCatches::default();
        let (may, hold) = say(7);
        let token = kept.expect(7, 5, hold);
        kept.forget_app(5);
        assert_eq!(may.0.get(), None);
        assert_eq!(kept.install(token, Some("late")), Some("late"));
    }

    #[test]
    fn a_catch_that_registers_goes_on_with_its_app() {
        let mut kept = KeptCatches::default();
        let (may, hold) = say(7);
        let token = kept.expect(7, 5, hold);
        let authority = kept.hand_on(5, 8).expect("one registers");
        authority.0.0.set(Some(8));
        // The display it left ends before the app takes the observer.
        kept.forget_display(7);
        assert_eq!(kept.install(token, Some("late")), None);
        assert_eq!(kept.on(8).copied().collect::<Vec<_>>(), ["late"]);
        assert_eq!(may.0.get(), Some(8));
    }

    #[test]
    fn an_app_has_one_catch() {
        let mut kept = KeptCatches::default();
        let (first, hold) = say(7);
        let token = kept.expect(7, 5, hold);
        let (launchs, hold) = say(7);
        kept.keep(7, 5, hold, "the launch's");
        assert_eq!((first.0.get(), launchs.0.get()), (None, Some(7)));
        assert_eq!(kept.install(token, Some("late")), Some("late"));
        assert_eq!(kept.of(5), Some(&"the launch's"));
        assert!(kept.hand_on(6, 8).is_none(), "another app");
    }

    #[test]
    fn a_catch_that_never_registered_leaves_room_for_another_try() {
        let mut kept = KeptCatches::default();
        let (_, hold) = say(7);
        let token = kept.expect(7, 5, hold);
        assert!(kept.has(5) && !kept.installed(5));
        assert_eq!(kept.install(token, None::<&str>), None);
        assert!(!kept.has(5));
        assert_eq!(kept.authorities(&[5]).count(), 0);
    }
}
