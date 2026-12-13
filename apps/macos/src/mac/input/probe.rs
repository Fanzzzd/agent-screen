use super::forwarder::keys_target_now;
use crate::model::{Rect, WindowTarget};
use agent_screen_model::viewer_keys::{Focus, Look, Secrecy, look_again_unanswered, settled};
use std::time::Duration;

/// Lookups of what has the keyboard in the target and its caret, in
/// global points. They run on their own thread, never the one that posts
/// input: a hung app answers each accessibility call only at its timeout.
/// A lookup asked for while one is waiting replaces it.
#[derive(Default, Clone, Copy)]
pub(super) struct Probe {
    /// The point of the user's last press in the Viewer.
    pub(super) pressed: Option<(f64, f64)>,
    /// The focus as the target last reported it since that press.
    pub(super) focus: Focus,
    /// The caret of the focused text element, as the target reports it
    /// since that press.
    pub(super) reported: Option<Rect>,
    /// The last lookup asked for, and the last answered.
    pub(super) asked: u64,
    answered: u64,
    /// Answers to lookups asked up to here are out of date: a press came
    /// since.
    floor: u64,
    /// The latest lookup asked for has answered since the focus last may
    /// have moved.
    pub(super) known: bool,
    /// When the latest lookup was asked for, to measure how long it took.
    asked_at: Option<(u64, std::time::Instant)>,
    /// The focused element as last looked up, as a hash.
    pub(super) element: Option<u64>,
    /// The focus may have moved, and no look has settled where it is
    /// (`viewer_keys::settled`): the element focused before, and the look
    /// just before this one.
    unsettled: bool,
    /// When the focus last may have moved: once the key or click that may
    /// have moved it went out.
    pub(super) moved_at: Option<std::time::Instant>,
    /// The point of the click the focus may have moved on, until a look
    /// settles it.
    pub(super) clicked: Option<(f64, f64)>,
    /// When the lookups for the latest ask began; a look again keeps it.
    pub(super) chain_at: Option<std::time::Instant>,
    pub(super) before: Option<u64>,
    previous: Option<Look>,
    /// The lookup waiting to run: the window keys went to, the display,
    /// and its number.
    pub(super) waiting: Option<(Option<WindowTarget>, Rect, u64)>,
}

impl Probe {
    pub(super) fn ask(&mut self) -> u64 {
        self.chain_at = Some(std::time::Instant::now());
        self.ask_again()
    }

    /// Another look for the same lookup.
    pub(super) fn ask_again(&mut self) -> u64 {
        self.asked += 1;
        self.asked_at = Some((self.asked, std::time::Instant::now()));
        self.asked
    }

    /// A press: what was looked up before it may have changed.
    pub(super) fn press(&mut self, at: (f64, f64)) {
        self.pressed = Some(at);
        self.focus = Focus::Other;
        self.reported = None;
        self.floor = self.asked;
        self.moved();
        self.clicked = Some(at);
    }

    /// The focus may have moved: unknown until a look settles it.
    pub(super) fn moved(&mut self) {
        self.known = false;
        self.unsettled = true;
        self.moved_at = Some(std::time::Instant::now());
        self.before = self.element;
        self.previous = None;
    }

    /// A lookup asked for since the last press has yet to answer.
    pub(super) fn pending(&self) -> bool {
        self.asked > self.answered.max(self.floor)
    }

    /// Whether the focus is a password field, as last looked up, or
    /// unknown since it may have moved.
    pub(super) fn secrecy(&self) -> Secrecy {
        match (self.known, self.focus) {
            (false, _) => Secrecy::Unknown,
            (true, Focus::Secure) => Secrecy::Secure,
            (true, _) => Secrecy::Open,
        }
    }

    /// Keep an answer unless a newer one, or a press, came since it was
    /// asked for.
    #[cfg(test)]
    pub(super) fn answer(&mut self, ticket: u64, focus: Focus, reported: Option<Rect>) -> bool {
        let seen = Seen {
            focus,
            ..Seen::default()
        };
        self.answer_look(ticket, seen, reported) != Answered::Stale
    }

    /// Keep an answer unless a newer one, or a press, came since it was
    /// asked for. Only the latest lookup tells where the focus is now, and
    /// after the focus may have moved, only once a look settles it: until
    /// then the answer asks for another look.
    pub(super) fn answer_look(
        &mut self,
        ticket: u64,
        seen: Seen,
        reported: Option<Rect>,
    ) -> Answered {
        if ticket <= self.floor || ticket <= self.answered {
            return Answered::Stale;
        }
        self.answered = ticket;
        self.focus = seen.focus;
        self.reported = reported;
        self.element = seen.element;
        if ticket != self.asked {
            return Answered::Kept;
        }
        if let Some((asked, at)) = self.asked_at
            && asked == ticket
        {
            note_lookup(at.elapsed());
        }
        let ms = |at: Option<std::time::Instant>| at.map_or(u64::MAX, crate::num::elapsed_ms);
        // A transient failure: look again while keys may wait for it.
        if seen.focus == Focus::Unanswered {
            self.known = false;
            return if look_again_unanswered(ms(self.chain_at)) {
                Answered::Again
            } else {
                Answered::Kept
            };
        }
        let look = Look {
            focus: seen.focus,
            element: seen.element,
            // Nothing focused is away from no click; an element without a
            // frame may be.
            under_click: self
                .clicked
                .filter(|_| seen.element.is_some())
                .map(|at| seen.frame.is_some_and(|frame| frame.contains(at))),
        };
        if !self.unsettled || settled(self.before, self.previous, look, ms(self.moved_at)) {
            self.known = true;
            self.unsettled = false;
            self.clicked = None;
            return Answered::Kept;
        }
        self.known = false;
        self.previous = Some(look);
        Answered::Again
    }

    /// The reported caret, else a caret-sized rect at the press.
    pub(super) fn rect(self) -> Option<Rect> {
        const HEIGHT: f64 = 18.0;
        self.reported.or_else(|| {
            self.pressed
                .map(|(x, y)| Rect::new(x, y - HEIGHT / 2.0, 0.0, HEIGHT))
        })
    }
}

/// What a lookup saw: the focus, the focused element as a hash, and its
/// frame in global points.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Seen {
    pub(super) focus: Focus,
    pub(super) element: Option<u64>,
    pub(super) frame: Option<Rect>,
}

/// What came of a lookup's answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Answered {
    /// Out of date: a newer lookup, or a press, came since it was asked.
    Stale,
    Kept,
    /// Kept, but it doesn't settle where the focus moved: look again.
    Again,
}

/// How long after an unsettled look the next one runs, and how long after
/// the key or click at the soonest: long enough for an app that moves its
/// focus some time after the key, as Chrome's renderer does, to have.
const LOOK_AGAIN: Duration = Duration::from_millis(40);

const LOOK_AGAIN_AFTER_MOVE: Duration = Duration::from_millis(100);

/// How long to wait before the next look, `since` the focus may have moved.
pub(super) fn look_again_in(since: Option<Duration>) -> Duration {
    let rest = since.map_or(Duration::ZERO, |since| {
        LOOK_AGAIN_AFTER_MOVE.saturating_sub(since)
    });
    LOOK_AGAIN.max(rest)
}

/// How long the latest focus lookups took, from asking to the answer, in
/// milliseconds, for tests: keys wait for them.
static LOOKUP_MS: std::sync::Mutex<Vec<f64>> = std::sync::Mutex::new(Vec::new());

fn note_lookup(took: Duration) {
    let mut list = LOOKUP_MS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if list.len() >= 256 {
        list.remove(0);
    }
    list.push(took.as_secs_f64() * 1000.0);
}

/// How long the latest focus lookups took, in milliseconds.
pub(crate) fn lookup_ms() -> Vec<f64> {
    LOOKUP_MS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// Run the lookups a display's Viewer asks for, the latest first, until
/// its Forwarder is gone.
pub(super) fn inspect_loop(probe: &std::sync::Weak<(std::sync::Mutex<Probe>, std::sync::Condvar)>) {
    loop {
        let Some(shared) = probe.upgrade() else {
            return;
        };
        let (lock, changed) = &*shared;
        let waiting = {
            let mut p = lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if p.waiting.is_none() {
                p = changed
                    .wait_timeout(p, Duration::from_secs(1))
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .0;
            }
            p.waiting.take()
        };
        let Some((focused, within, ticket)) = waiting else {
            continue;
        };
        let target = keys_target_now(focused, within);
        let (focus, reported, element, frame) =
            target.map_or((Focus::Other, None, None, None), crate::mac::ax::text_focus);
        log::debug!("input: focus of {target:?} is {focus:?}, caret {reported:?}");
        let mut p = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let seen = Seen {
            focus,
            element,
            frame,
        };
        let answered = p.answer_look(ticket, seen, reported);
        changed.notify_all();
        drop(p);
        match answered {
            Answered::Stale => {}
            // Keys held for the answer go on, and a composition already
            // started must not reach a password field, committed or not.
            Answered::Kept => {
                crate::mac::native::main_async(crate::mac::viewer_input::lookup_answered);
            }
            Answered::Again => {
                let since = {
                    let p = lock
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    p.moved_at.map(|at| at.elapsed())
                };
                std::thread::sleep(look_again_in(since));
                let mut p = lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                // Unless a newer lookup was asked for meanwhile.
                if p.waiting.is_none() && p.asked == ticket {
                    let again = p.ask_again();
                    p.waiting = Some((focused, within, again));
                }
            }
        }
    }
}
