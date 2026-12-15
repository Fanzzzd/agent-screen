use super::*;

const STEP_END: Promise = Promise {
    in_seconds: None,
    at_step_end: true,
};

fn intent(purpose: &str, secs: u64) -> Intent {
    Intent::from_raw(Some(purpose), Some(secs))
}

struct Case {
    d: Displays<()>,
    w: WindowId,
    app: &'static str,
}

impl Case {
    fn new(w: WindowId, app: &'static str) -> Self {
        Self {
            d: sessions(),
            w,
            app,
        }
    }

    fn set_turn(&mut self, holder: DisplayId, turn: Turn) {
        self.d.turns.set_turn(holder, self.w, 30, self.app, turn);
    }

    fn promise(&mut self, holder: DisplayId, promise: Promise, purpose: Option<&str>, now: u64) {
        self.d.turns.set_turn_with(
            holder,
            self.w,
            30,
            self.app,
            Turn::Free,
            promise,
            purpose,
            now,
        );
    }

    fn join(&mut self, holder: DisplayId, waiter: DisplayId, intent: Intent, now: u64) {
        self.d
            .turn_join_with_intent(self.w, holder, 30, self.app, waiter, intent, now);
    }

    fn call_start(&mut self, holder: DisplayId, now: u64) {
        self.d
            .turns
            .call_start(holder, Some(self.w), Call::Input, now);
    }

    fn call_end(&mut self, holder: DisplayId, now: u64) {
        self.d
            .turns
            .call_end(holder, Some(self.w), Call::Input, now);
    }

    fn next(&self, now: u64) -> Next {
        self.d.turn_next(self.w, now)
    }

    fn moved(&mut self, to: DisplayId, why: Why, now: u64) {
        assert!(self.d.turn_moved_if(self.w, to, why, None, now, None, None));
    }

    fn slot(&self) -> &Slot {
        self.d.turns.slot(self.w).unwrap()
    }

    fn want_purpose(&mut self, holder: DisplayId, now: u64) -> Option<String> {
        self.d.turn_entries(holder, Some(self.w), now)[0]
            .want
            .as_ref()
            .and_then(|x| x.purpose.clone())
    }

    fn next_waiter(&self, now: u64) -> Option<DisplayId> {
        self.d.next_waiter(self.slot(), now).map(|w| w.display)
    }

    fn away_short_visit(&self) -> bool {
        self.slot().away.as_ref().unwrap().short_visit
    }
}

#[test]
fn at_step_end_promise_yields_right_after_input_finishes() {
    let mut c = Case::new(43, "WeCom");
    c.call_start(7, 1_000);
    c.promise(7, STEP_END, Some("sending reply"), 1_000);
    c.join(7, 8, Intent::default(), 1_100);
    // Never cuts short the in-flight input call.
    assert_eq!(c.next(1_100), Next::Stay);
    assert_eq!(c.d.turn_entries(8, Some(c.w), 1_100)[0].eta, Some(0));

    // The moment the input call ends, yields immediately (no 30 s delay).
    c.call_end(7, 1_200);
    assert_eq!(c.next(1_200), Next::To(8, Why::Free));
}

#[test]
fn short_visit_jumps_in_between_steps_and_returns_automatically() {
    let mut c = Case::new(44, "Outlook");
    // Holder 7 just touched the window 2 s ago (normally waits 30 s idle).
    c.d.turns.touch(7, c.w, 10_000);
    // Long waiter 8 joins first (120 s): must wait.
    c.join(7, 8, intent("long export", 120), 11_000);
    assert_eq!(c.next(12_000), Next::Stay);

    // Short waiter 9 joins (10 s <= 30 s): jumps in right between steps!
    c.join(7, 9, intent("1 click", 10), 12_000);
    assert_eq!(c.next(12_000), Next::To(9, Why::ShortVisit));
    // Holder's `want` names the actual next taker (`pick_waiter` picks short waiter 9).
    assert_eq!(c.want_purpose(7, 12_000).as_deref(), Some("1 click"));

    // Once long waiter 8 reaches the 60 s anti-starvation floor (71_000 ms),
    // short waiter 9 can no longer jump ahead and holder's `want` points to 8.
    c.d.turns.touch(7, c.w, 70_000);
    assert_eq!(c.next(71_000), Next::Stay);
    assert_eq!(c.want_purpose(7, 71_000).as_deref(), Some("long export"));

    // Reset time to before starvation (12_000 ms) so short visit 9 takes the window.
    assert_eq!(c.next(12_000), Next::To(9, Why::ShortVisit));

    // Never interrupts an in-flight input or read call.
    c.call_start(7, 12_000);
    assert_eq!(c.next(12_000), Next::Stay);
    c.call_end(7, 12_100);
    assert_eq!(c.next(12_100), Next::To(9, Why::ShortVisit));

    // Moving with ShortVisit records `away` back to 7 and adopts 9's purpose.
    c.moved(9, Why::ShortVisit, 12_100);
    assert_eq!(c.slot().away.as_ref().unwrap().from, 7);
    assert_eq!(c.slot().purpose.as_deref(), Some("1 click"));

    // Even while long waiter 8 IS STILL IN FLIGHT, finishing a ShortVisit
    // (`done` or display end) MUST return the window to holder 7, never hand
    // an actively-used window straight to long waiter 8.
    c.set_turn(9, Turn::Done);
    assert_eq!(c.next(12_300), Next::Back(7, Why::Done));
    assert_eq!(
        c.d.turn_on_end(c.w, c.slot(), 12_300),
        Next::Back(7, Why::End)
    );

    // Even when a short waiter jumps ahead of a long waiter on a Free
    // window (`Why::Free`), finishing the short visit returns to holder 7
    // before long waiter 8.
    let mut c2 = Case::new(47, "Outlook");
    c2.set_turn(7, Turn::Free);
    c2.join(7, 8, intent("long export", 120), 10_000);
    c2.join(7, 9, intent("quick check", 10), 11_000);
    assert_eq!(c2.next(11_000), Next::To(9, Why::Free));
    c2.moved(9, Why::Free, 11_000);
    assert!(c2.away_short_visit());
    c2.set_turn(9, Turn::Done);
    assert_eq!(c2.next(11_500), Next::Back(7, Why::Done));
}

#[test]
fn unclaimed_matured_promise_clears_when_holder_resumes_input_without_waiters() {
    let mut c = Case::new(45, "Outlook");
    let in_10s = Promise {
        in_seconds: Some(10),
        at_step_end: false,
    };
    c.promise(7, in_10s, Some("batch"), 1_000);
    // Promise matures at 11_000 ms with nobody waiting; holder starts fresh input at 20_000 ms.
    c.call_start(7, 20_000);
    c.call_end(7, 20_100);
    assert_eq!(c.slot().yield_at_ms, None);
    assert!(!c.slot().at_step_end);
    // A long waiter arriving later at 21_000 ms must NOT immediately steal
    // the window with `why: free` from the stale unclaimed promise.
    c.join(7, 8, intent("later task", 120), 21_000);
    assert_eq!(c.next(21_000), Next::Stay);

    // Overlapping input calls while `at_step_end` is armed must NOT clear
    // `at_step_end` before the in-flight input finishes.
    let mut c2 = Case::new(48, "WeCom");
    c2.call_start(7, 1_000);
    c2.promise(7, STEP_END, None, 1_050);
    c2.call_start(7, 1_100);
    c2.join(7, 8, intent("long task", 120), 1_150);
    assert_eq!(c2.next(1_150), Next::Stay);
    c2.call_end(7, 1_200);
    assert_eq!(c2.next(1_200), Next::Stay);
    c2.call_end(7, 1_300);
    assert_eq!(c2.next(1_300), Next::To(8, Why::Free));
}

#[test]
fn short_visit_promoted_during_normal_visit_returns_to_home_before_long_waiter() {
    let mut c = Case::new(77, "Outlook");
    // `sessions()` has live displays 7 (A), 8 (B), 9 (C); add 10 (long waiter D).
    c.d.add(
        10,
        "Display 10".into(),
        (1280.0, 800.0),
        Some(owner("s4", "Cursor", "Long", 4)),
        (),
    );
    // Normal visit: A (7) frees the window and B (8, long waiter) takes it.
    c.set_turn(7, Turn::Free);
    c.join(7, 8, intent("batch export", 90), 1_050);
    assert_eq!(c.next(1_050), Next::To(8, Why::Free));
    c.moved(8, Why::Free, 1_100);
    assert!(!c.away_short_visit());

    // While B holds A's window, long waiter D (10) joins first, then short waiter C (9).
    c.join(8, 10, intent("long sync", 120), 2_000);
    c.join(8, 9, intent("quick check", 10), 2_100);

    // `next_waiter` (used by Peek) picks short waiter C before 60 s starvation,
    // and switches to long waiter D once D has waited 60 s.
    assert_eq!(c.next_waiter(2_200), Some(9));
    assert_eq!(c.next_waiter(62_000), Some(10));

    // B finishes (`free`): short waiter C jumps ahead of long waiter D.
    c.set_turn(8, Turn::Free);
    assert_eq!(c.next(3_000), Next::To(9, Why::Free));
    c.moved(9, Why::Free, 3_100);
    assert!(
        c.away_short_visit(),
        "short waiter promoted during a normal visit must mark the active away slot short_visit"
    );

    // When C finishes (`done`), the window returns to A (7), NOT long waiter D (10).
    c.set_turn(9, Turn::Done);
    assert_eq!(c.next(4_000), Next::Back(7, Why::Done));

    // Even with NO calls in flight, holder's `turns.want` and `next_waiter`
    // (Peek) agree on short-visit ordering and the 60 s starvation floor.
    let mut c2 = Case::new(78, "Outlook");
    c2.join(7, 8, intent("long export", 120), 1_000);
    c2.join(7, 9, intent("quick check", 10), 1_500);
    leave_waiter(&mut c2.d.turns, c2.w, 8, 1_100);
    leave_waiter(&mut c2.d.turns, c2.w, 9, 1_600);
    assert_eq!(c2.next_waiter(2_000), Some(9));
    assert_eq!(c2.want_purpose(7, 2_000).as_deref(), Some("quick check"));
    assert_eq!(c2.next_waiter(62_000), Some(8));
    assert_eq!(c2.want_purpose(7, 62_000).as_deref(), Some("long export"));
}
