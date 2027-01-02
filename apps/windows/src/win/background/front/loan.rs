//! The front lent to real input, and where the user goes meanwhile.
use super::super::win_impl::live;
use super::{
    ACT_TIMEOUT, Acted, GIVING, HWND, Instant, KEEPER, Keeper, LINGER, Ordering, SETTLED, STEP,
    SWITCHING, TURNS, Watch, Went, WindowError, front, keys, leads_elsewhere, null_mut, owner_of,
    process_of,
};
use std::time::Duration;

/// The front belongs to real input that the user lets take it, until this drops.
pub(in crate::win) struct FrontLoan {
    /// The window to give the front back to. Null until `activates`.
    pub(in crate::win) users: HWND,
    /// Where the user was once the background input had settled.
    was: HWND,
    /// Since when the user is on the way to a window that has yet to take the front.
    leaving: Option<Instant>,
    /// The user is where they wanted to go. Letting go of the button after the loan only ends
    /// the click that led there.
    arrived: bool,
    /// No window had the front once the input was over.
    nobody: bool,
    target: HWND,
    pub(in crate::win) apps: Vec<u32>,
    owner: usize,
}

impl FrontLoan {
    /// Wait until no background input can bring a window to the front any more.
    pub(in crate::win) fn begin(target: u64) -> Result<Self, WindowError> {
        if std::mem::replace(&mut KEEPER.lock().lent, true) {
            return Err(WindowError::FrontLent(target));
        }
        let hwnd = usize::try_from(target).unwrap_or(0) as HWND;
        let mut loan = Self {
            users: null_mut(),
            was: null_mut(),
            leaving: None,
            arrived: false,
            nobody: false,
            target: hwnd,
            apps: vec![process_of(hwnd)],
            owner: owner_of(hwnd) as usize,
        };
        KEEPER.lock().went = None;
        let start = Instant::now();
        loan.was = loop {
            let mut keeper = KEEPER.lock();
            let Keeper { watch, acted, .. } = &mut *keeper;
            if let Some(watch) = watch {
                watch.look(acted, front());
            }
            let waited = start.elapsed();
            let users = keeper.user(waited);
            keeper.acting();
            if !users.is_null() && keeper.acted.iter().all(|a| a.real) {
                keeper.taken = true;
                break users;
            }
            drop(keeper);
            if waited > SETTLED {
                return Err(WindowError::ForegroundDenied(target));
            }
            std::thread::sleep(STEP);
        };
        if GIVING.try_lock_for(ACT_TIMEOUT).is_none() {
            return Err(WindowError::ForegroundDenied(target));
        }
        Ok(loan)
    }

    /// The target comes to the front next. The user may have gone to another window since
    /// `begin`, which is then the one they get back.
    pub(in crate::win) fn activates(&mut self) {
        let mut keeper = KEEPER.lock();
        let Keeper { watch, acted, .. } = &mut *keeper;
        if let Some(watch) = watch {
            watch.look(acted, front());
            self.arrived = watch.arrived;
        }
        let users = keeper.user(Duration::ZERO);
        self.users = if users.is_null() { self.was } else { users };
    }

    /// The input is over. A user who went to another window during it stays there. Returns the
    /// window in front.
    pub(in crate::win) fn settle(&mut self) -> HWND {
        let front = front();
        self.settle_at(front);
        front
    }

    fn settle_at(&mut self, front: HWND) {
        self.nobody = front.is_null();
        self.users = match KEEPER.lock().went.take() {
            Some(Went::To(window, _)) => window as HWND,
            Some(Went::OnTheWay(at)) if front.is_null() || front == self.target => {
                (self.leaving, self.arrived) = (Some(at), false);
                return;
            }
            Some(Went::OnTheWay(_)) => front,
            None => return,
        };
        self.arrived = !leads_elsewhere(self.users);
    }

    /// Whether the user's window comes to the front by itself.
    pub(in crate::win) const fn user_arrives(&self) -> bool {
        self.nobody && self.leaving.is_some()
    }

    /// Keep the window of the user in front of what the input may still bring up. The target may
    /// still have the front, when Windows did not give it back.
    fn hand_over(&mut self, keeper: &mut Keeper, front: HWND) {
        // The app may read the input, and open a window for it, only now.
        // What the last real input asked for may come up only now as well.
        let mut until = Instant::now() + LINGER;
        if self.leaving.is_some() {
            // When no window arrives, there is still time to give the front back.
            until += SWITCHING;
        }
        for acted in &mut keeper.acted {
            acted.linger(until);
        }
        // The keys and clicks of the loan are not the user's.
        keeper.watch = None;
        let acted = Acted {
            turn: TURNS.fetch_add(1, Ordering::Relaxed),
            apps: std::mem::take(&mut self.apps),
            owner: self.owner,
            until: Some(until),
            click: None,
            real: true,
        };
        keeper.protect(self.users, acted);
        if let Some(watch) = &mut keeper.watch {
            (watch.switched, watch.arrived) = (self.leaving, self.arrived);
            let in_front = !self.nobody && front == self.target;
            let brought = keeper.acted.iter().any(|a| a.brought(front, self.users));
            watch.brought = (in_front || brought && !self.user_arrives()).then_some(front as usize);
            watch.lent = (self.leaving.is_some() && in_front).then_some(self.target as usize);
        }
    }
}

impl Drop for FrontLoan {
    fn drop(&mut self) {
        let mut keeper = KEEPER.lock();
        (keeper.lent, keeper.taken) = (false, false);
        if self.users.is_null() {
            // Nothing came to the front, so the watch goes on where it was.
            return;
        }
        self.hand_over(&mut keeper, front());
    }
}

/// Watches where the user goes while real input holds keys down in `target`.
pub(in crate::win) struct HeldInFront {
    target: HWND,
    /// The apps that take the keys, and may open a window for them.
    apps: Vec<u32>,
    watch: Watch,
    held: Vec<u16>,
}

impl HeldInFront {
    /// Begins before the keys in `held` go down, which are not the user's.
    pub(in crate::win) fn new(target: u64, mut apps: Vec<u32>, held: Vec<u16>) -> Self {
        let target = usize::try_from(target).unwrap_or(0) as HWND;
        let mut watch = Watch::new(target);
        watch.brought = Some(target as usize);
        hide(&held, &mut watch.keys);
        apps.push(process_of(target));
        Self {
            target,
            apps,
            watch,
            held,
        }
    }

    /// Whether the target still has the front, also when no other window has it yet. When the
    /// user took it to another window, the loan leaves them there.
    pub(in crate::win) fn look(&mut self) -> bool {
        self.see(keys(), front())
    }

    fn see(&mut self, mut keys: Vec<i16>, front: HWND) -> bool {
        hide(&self.held, &mut keys);
        self.watch.note(keys, front);
        let recent = |at: &Instant| at.elapsed() < SWITCHING;
        let switched = self.watch.switched.filter(recent);
        let newer = |then: Instant| self.watch.began.is_some_and(|at| at > then);
        if front == self.target {
            // The window they clicked may take the front only after the last look.
            let went = &mut KEEPER.lock().went;
            if !matches!(*went, Some(Went::To(_, then)) if !newer(then)) {
                *went = switched.map(Went::OnTheWay);
            }
            return true;
        }
        if let Some(at) = switched {
            let went = &mut KEEPER.lock().went;
            let arrived = matches!(*went, Some(Went::To(there, then)) if !newer(then)
                && live(there as u64).is_ok_and(|there| !leads_elsewhere(there)));
            // The keys may open a window after the user has gone to another one.
            let opened = arrived && self.apps.contains(&process_of(front));
            if !front.is_null() && !opened {
                *went = Some(Went::To(front as usize, at));
            } else if went.is_none() {
                *went = Some(Went::OnTheWay(at));
            }
        }
        if !front.is_null() {
            let went = &KEEPER.lock().went;
            let chosen = matches!(*went, Some(Went::To(there, _)) if there == front as usize);
            let brought = !chosen && self.apps.contains(&process_of(front));
            self.watch.brought = brought.then_some(front as usize);
        }
        false
    }
}

/// Make `held` look the same in every reading, on both sides of the keyboard.
fn hide(held: &[u16], keys: &mut [i16]) {
    for &vk in held {
        let sides = match vk {
            0x10 | 0xA0 | 0xA1 => [0x10, 0xA0, 0xA1],
            0x11 | 0xA2 | 0xA3 => [0x11, 0xA2, 0xA3],
            0x12 | 0xA4 | 0xA5 => [0x12, 0xA4, 0xA5],
            _ => [vk; 3],
        };
        for vk in sides {
            if let Some(key) = keys.get_mut(usize::from(vk)) {
                *key = 0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::attach::tests::{front_window, go_to, with_front};
    use super::super::super::hold::tests::answer_sent;
    use super::super::{Seen, desktop, pointed};
    use super::*;
    use crate::win::background::frame::display_of;
    use crate::win::cursor_guard::WindowsCursorGuard;
    use crate::win::input::{Loan, LoanCancel, LoanPermit, with_front as lend_front};
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DestroyWindow, GA_ROOT, GWL_STYLE, GetAncestor, GetCursorPos, MoveWindow, SW_SHOWNA,
        SetWindowLongW, ShowWindow, WS_POPUP,
    };

    /// The watch over the windows of a test ends before they do.
    fn watch_ends() {
        while KEEPER.lock().watch.is_some() {
            answer_sent();
            std::thread::sleep(STEP);
        }
    }

    #[test]
    fn a_loan_gives_the_front_back_to_where_the_user_went_meanwhile() {
        for activates in [false, true] {
            with_front(|| {
                let (users, target) = (front_window(), front_window());
                go_to(users, || front() == users);
                let mut loan = FrontLoan::begin(target as u64).unwrap();
                assert_eq!(loan.was, users);
                go_to(target, || front() == target);
                if activates {
                    loan.activates();
                    assert_eq!(loan.users, target);
                }
                drop(loan);
                let start = Instant::now();
                while start.elapsed() < STEP * 20 {
                    answer_sent();
                    assert_eq!(front(), target);
                    std::thread::sleep(Duration::from_millis(1));
                }
                watch_ends();
                for hwnd in [users, target] {
                    // SAFETY: the window belongs to this thread.
                    unsafe { DestroyWindow(hwnd) };
                }
            });
        }
    }

    #[test]
    fn a_loan_leaves_the_user_in_the_window_they_went_to_during_a_key_hold() {
        const LEFT: usize = 0x01;
        const ALT: u16 = 0x12;
        const LEFT_ALT: usize = 0xA4;
        for clicked in [false, true] {
            with_front(|| {
                let (users, target, other) = (front_window(), front_window(), front_window());
                go_to(users, || front() == users);
                let mut loan = FrontLoan::begin(target as u64).unwrap();
                loan.activates();
                assert_eq!(loan.users, users);
                go_to(target, || front() == target);
                let mut held = HeldInFront::new(target as u64, Vec::new(), vec![ALT]);
                let mut keys = vec![0; 0xFF];
                held.watch.keys.clone_from(&keys);
                keys[usize::from(ALT)] = i16::MIN;
                keys[LEFT_ALT] = i16::MIN;
                // The user is faster than the first look. The held key may open a window as
                // well, which is not where the user went.
                keys[LEFT] = i16::from(clicked);
                go_to(other, || front() == other);
                assert!(!held.see(keys, other));
                loan.settle();
                let goes_on = if clicked { other } else { users };
                assert_eq!(loan.users, goes_on);
                drop(loan);
                let watched = KEEPER.lock().watch.as_ref().map(|watch| watch.window);
                assert_eq!(watched, Some(goes_on as usize));
                watch_ends();
                for hwnd in [users, target, other] {
                    // SAFETY: the window belongs to this thread.
                    unsafe { DestroyWindow(hwnd) };
                }
            });
        }
    }

    #[test]
    fn a_key_hold_ends_while_no_window_has_the_front() {
        const LEFT: usize = 0x01;
        for clicked in [false, true] {
            with_front(|| {
                watch_ends();
                let (users, target) = (front_window(), front_window());
                go_to(users, || front() == users);
                let mut loan = FrontLoan::begin(target as u64).unwrap();
                loan.activates();
                assert_eq!(loan.users, users);
                go_to(target, || front() == target);
                let mut held = HeldInFront::new(target as u64, Vec::new(), vec![0x12]);
                let mut keys = vec![0; 0xFF];
                held.watch.keys.clone_from(&keys);
                keys[LEFT] = i16::from(clicked);
                assert!(!held.see(keys, null_mut()));
                loan.settle_at(null_mut());
                assert_eq!((loan.users, loan.user_arrives()), (users, clicked));
                // The busy window that the user clicked takes the front late. It may even be
                // one of the app.
                drop(loan);
                let follows = || {
                    let keeper = KEEPER.lock();
                    let watched = keeper.watch.as_ref().map(|watch| watch.window);
                    watched == Some(target as usize) && front() == target
                };
                let start = Instant::now();
                while start.elapsed() < STEP * 20 {
                    answer_sent();
                    std::thread::sleep(Duration::from_millis(1));
                }
                assert_eq!(follows(), clicked);
                watch_ends();
                for hwnd in [users, target] {
                    // SAFETY: the window belongs to this thread.
                    unsafe { DestroyWindow(hwnd) };
                }
            });
        }
    }

    #[test]
    fn a_window_the_user_clicked_at_the_end_of_a_key_hold_may_take_the_front_late() {
        const LEFT: usize = 0x01;
        for clicked in [false, true] {
            with_front(|| {
                watch_ends();
                let (users, target) = (front_window(), front_window());
                go_to(users, || front() == users);
                let mut loan = FrontLoan::begin(target as u64).unwrap();
                loan.activates();
                go_to(target, || front() == target);
                let mut held = HeldInFront::new(target as u64, Vec::new(), vec![0x12]);
                let mut keys = vec![0; 0xFF];
                held.watch.keys.clone_from(&keys);
                keys[LEFT] = i16::from(clicked);
                assert!(held.see(keys, target));
                assert_eq!(loan.settle(), target);
                // Until a window comes, here the one of the app, the user gets theirs back.
                assert!(!loan.user_arrives());
                assert_eq!(loan.users, users);
                go_to(users, || front() == users);
                drop(loan);
                let turn = KEEPER.lock().watch.as_ref().unwrap().turn;
                let seen = KEEPER.lock().look(turn, target).unwrap().1;
                let expected = if clicked {
                    Seen::Kept
                } else {
                    Seen::Lost(target as usize)
                };
                assert!(seen == expected);
                watch_ends();
                for hwnd in [users, target] {
                    // SAFETY: the window belongs to this thread.
                    unsafe { DestroyWindow(hwnd) };
                }
            });
        }
    }

    #[test]
    fn the_user_gets_the_front_back_when_the_window_they_went_to_never_takes_it() {
        with_front(|| {
            let (users, target) = (front_window(), front_window());
            // The user switches right before the loan ends.
            let switched = Instant::now();
            let mut keeper = Keeper {
                watch: None,
                acted: Vec::new(),
                lent: false,
                taken: false,
                went: None,
            };
            let mut loan = FrontLoan {
                users,
                was: users,
                leaving: Some(switched),
                arrived: false,
                nobody: true,
                target,
                apps: vec![process_of(target)],
                owner: owner_of(target) as usize,
            };
            loan.hand_over(&mut keeper, null_mut());
            let turn = keeper.watch.as_ref().unwrap().turn;
            let mut look = || keeper.look(turn, null_mut()).unwrap();
            let lost = (users as usize, Seen::Lost(0));
            while look() != lost {
                assert!(look().1 != Seen::Over);
                std::thread::sleep(STEP);
            }
            assert!(switched.elapsed() >= SWITCHING);
            // Long enough to ask a busy app.
            let given = Instant::now();
            while given.elapsed() < LINGER / 2 {
                assert!(look() == lost);
                std::thread::sleep(STEP);
            }
            loan.users = null_mut();
            for hwnd in [users, target] {
                // SAFETY: the window belongs to this thread.
                unsafe { DestroyWindow(hwnd) };
            }
        });
    }

    #[test]
    fn a_target_that_takes_the_front_back_does_not_undo_where_the_user_went() {
        const LEFT: usize = 0x01;
        for clicks_again in [false, true] {
            with_front(|| {
                watch_ends();
                let (users, target, other) = (front_window(), front_window(), front_window());
                go_to(users, || front() == users);
                let mut loan = FrontLoan::begin(target as u64).unwrap();
                loan.activates();
                let mut held = HeldInFront::new(target as u64, Vec::new(), vec![0x12]);
                let up = vec![0; 0xFF];
                let mut clicked = up.clone();
                clicked[LEFT] = i16::MIN | 1;
                held.watch.keys.clone_from(&up);
                assert!(held.see(up.clone(), target));
                assert!(!held.see(clicked.clone(), other));
                // A window of the app that takes the keys comes up after it.
                assert!(!held.see(clicked.clone(), users));
                // Letting go of the button ends the same click.
                assert!(held.see(up.clone(), target));
                if clicks_again {
                    assert!(held.see(clicked.clone(), target));
                }
                loan.settle_at(target);
                // A newer click is on its way elsewhere, so nothing tells where they are.
                let goes_on = if clicks_again { users } else { other };
                assert_eq!(loan.users, goes_on);
                assert_eq!(loan.leaving.is_some(), clicks_again);
                if !clicks_again {
                    // The same click may also end after the loan.
                    let mut keeper = Keeper {
                        watch: None,
                        acted: Vec::new(),
                        lent: false,
                        taken: false,
                        went: None,
                    };
                    loan.hand_over(&mut keeper, target);
                    let watch = keeper.watch.as_mut().unwrap();
                    watch.keys = clicked;
                    watch.note(up, target);
                    let turn = watch.turn;
                    let (_, seen) = keeper.look(turn, target).unwrap();
                    assert!(seen == Seen::Lost(target as usize));
                }
                drop(loan);
                watch_ends();
                for hwnd in [users, target, other] {
                    // SAFETY: the window belongs to this thread.
                    unsafe { DestroyWindow(hwnd) };
                }
            });
        }
    }

    #[test]
    fn a_target_that_stays_in_front_is_not_where_the_user_went() {
        with_front(|| {
            let (users, target) = (front_window(), front_window());
            for (returns, clicks_again) in [(false, false), (true, false), (false, true)] {
                let mut keeper = Keeper {
                    watch: None,
                    acted: Vec::new(),
                    lent: false,
                    taken: false,
                    went: None,
                };
                let mut loan = FrontLoan {
                    users,
                    was: users,
                    leaving: Some(Instant::now()),
                    arrived: false,
                    nobody: false,
                    target,
                    apps: vec![process_of(target)],
                    owner: owner_of(target) as usize,
                };
                loan.hand_over(&mut keeper, target);
                let turn = keeper.watch.as_ref().unwrap().turn;
                let mut look = |front| keeper.look(turn, front).unwrap();
                let lost = (users as usize, Seen::Lost(target as usize));
                assert!(look(target) == lost && look(target) == lost);
                // The click that began during the input ends.
                let up = vec![0; 0xFF];
                let mut down = up.clone();
                down[0x01] = i16::MIN;
                let watch = keeper.watch.as_mut().unwrap();
                watch.keys.clone_from(&down);
                watch.note(up, target);
                let mut look = |front| keeper.look(turn, front).unwrap();
                assert!(look(target) == lost);
                if clicks_again {
                    keeper.watch.as_mut().unwrap().note(down, target);
                    assert!(keeper.look(turn, target).unwrap().1 == Seen::Kept);
                    loan.users = null_mut();
                    continue;
                }
                if returns {
                    // Once the user has their window back, the click may bring one of the app.
                    assert!(look(users) == (users as usize, Seen::Kept));
                    assert!(look(target).1 == Seen::Kept);
                }
                loan.users = null_mut();
            }
            for hwnd in [users, target] {
                // SAFETY: the window belongs to this thread.
                unsafe { DestroyWindow(hwnd) };
            }
        });
    }

    #[test]
    fn enter_in_a_window_the_input_brought_does_not_take_the_user_to_the_next_one() {
        const ENTER: usize = 0x0D;
        let up = vec![0; 0xFF];
        let mut enter = up.clone();
        enter[ENTER] = i16::MIN;
        // The dialog that Enter opens may come up before the next look.
        for looks_between in [false, true] {
            with_front(|| {
                watch_ends();
                let (users, target, dialog) = (front_window(), front_window(), front_window());
                go_to(users, || front() == users);
                let mut loan = FrontLoan::begin(target as u64).unwrap();
                loan.activates();
                let mut held = HeldInFront::new(target as u64, Vec::new(), vec![0x12]);
                held.watch.keys.clone_from(&up);
                if looks_between {
                    assert!(held.see(enter.clone(), target));
                    assert!(held.see(up.clone(), target));
                }
                assert!(!held.see(enter.clone(), dialog));
                // Another one, now in the dialog.
                assert!(!held.see(up.clone(), dialog));
                assert!(!held.see(enter.clone(), dialog));
                assert!(KEEPER.lock().went.is_none());
                loan.settle_at(dialog);
                assert_eq!(loan.users, users);
                // Enter may also come right after the loan, before the first look. This user
                // works in another app.
                loan.users = desktop();
                for taker in [target, dialog] {
                    let mut keeper = Keeper {
                        watch: None,
                        acted: Vec::new(),
                        lent: false,
                        taken: false,
                        went: None,
                    };
                    loan.apps = vec![process_of(target)];
                    loan.hand_over(&mut keeper, taker);
                    let watch = keeper.watch.as_mut().unwrap();
                    watch.keys.clone_from(&up);
                    watch.note(enter.clone(), taker);
                    let turn = watch.turn;
                    let lost = Seen::Lost(taker as usize);
                    assert!(keeper.look(turn, taker) == Some((desktop() as usize, lost)));
                }
                loan.users = users;
                drop(loan);
                watch_ends();
                for hwnd in [users, target, dialog] {
                    // SAFETY: the window belongs to this thread.
                    unsafe { DestroyWindow(hwnd) };
                }
            });
        }
    }

    #[test]
    fn a_click_takes_the_user_to_the_target_only_when_it_lands_there() {
        const SS_NOTIFY: u32 = 0x0100;
        with_front(|| {
            watch_ends();
            let (users, target) = (front_window(), front_window());
            // SAFETY: the window belongs to this thread.
            unsafe {
                // Otherwise the pointer goes through the window.
                SetWindowLongW(target, GWL_STYLE, (WS_POPUP | SS_NOTIFY).cast_signed());
                ShowWindow(target, SW_SHOWNA);
            }
            go_to(target, || front() == target);
            for lands in [false, true] {
                let mut at = POINT { x: 0, y: 0 };
                // SAFETY: writes a local; the window belongs to this thread.
                unsafe {
                    GetCursorPos(&raw mut at);
                    let left = if lands { at.x - 20 } else { at.x + 20 };
                    MoveWindow(target, left, at.y - 20, 50, 50, 0);
                }
                assert_eq!(pointed() == target, lands);
                let mut watch = Watch::new(users);
                watch.brought = Some(target as usize);
                let acted = Acted {
                    turn: 0,
                    apps: vec![process_of(target)],
                    owner: target as usize,
                    until: Some(Instant::now() + SWITCHING),
                    click: None,
                    real: false,
                };
                let mut keys = vec![0; 0xFF];
                watch.keys.clone_from(&keys);
                keys[0x01] = i16::MIN;
                watch.note(keys, target);
                assert!(watch.look(&[acted], target) == Seen::Kept);
                let there = if lands { target } else { users };
                assert_eq!(watch.window, there as usize);
            }
            for hwnd in [users, target] {
                // SAFETY: the window belongs to this thread.
                unsafe { DestroyWindow(hwnd) };
            }
        });
    }

    #[test]
    fn the_pointer_may_reach_an_agent_display_only_during_pointer_input() {
        with_front(|| {
            watch_ends();
            let (target, users) = (front_window(), front_window());
            let (pid, display) = (process_of(target), display_of(target).unwrap());
            let mut at = POINT { x: 0, y: 0 };
            // SAFETY: writes a local, and reads the relation of a window handle.
            let there = unsafe {
                GetCursorPos(&raw mut at);
                GetAncestor(pointed(), GA_ROOT)
            };
            let point = [((at.x, at.y), there)];
            let fence = WindowsCursorGuard::new();
            let paused = || fence.state().lock().loan_depth();
            for (points, open) in [(&[][..], 0), (&point[..], 1)] {
                go_to(target, || front() == target);
                go_to(users, || front() == users);
                let permit = LoanPermit::new_authorized_with_cancel(1, LoanCancel::default())
                    .for_target(pid, display);
                let loan = Loan {
                    permit: &permit,
                    fence: &fence,
                };
                lend_front(loan, target as u64, points, None, |_| {
                    assert_eq!(paused(), open);
                    Ok(())
                })
                .unwrap();
                assert_eq!(paused(), 0);
                watch_ends();
            }
            for hwnd in [target, users] {
                // SAFETY: the window belongs to this thread.
                unsafe { DestroyWindow(hwnd) };
            }
        });
    }

    #[test]
    fn a_window_in_front_gets_no_input_once_it_moves_to_another_display() {
        with_front(|| {
            watch_ends();
            let (target, users) = (front_window(), front_window());
            let (pid, display) = (process_of(target), display_of(target).unwrap());
            go_to(target, || front() == target);
            go_to(users, || front() == users);
            let permit = LoanPermit::new_authorized_with_cancel(1, LoanCancel::default())
                .for_target(pid, display);
            let loan = Loan {
                permit: &permit,
                fence: &WindowsCursorGuard::new(),
            };
            let refused = lend_front(loan, target as u64, &[], None, |may_send| {
                may_send().unwrap();
                // SAFETY: the window belongs to this thread.
                unsafe { MoveWindow(target, display.x - 40, display.y, 50, 50, 0) };
                assert_eq!(front(), target);
                may_send()
            });
            assert!(
                matches!(refused, Err(WindowError::MovedAway(_))),
                "{refused:?}"
            );
            watch_ends();
            for hwnd in [target, users] {
                // SAFETY: the window belongs to this thread.
                unsafe { DestroyWindow(hwnd) };
            }
        });
    }
}
