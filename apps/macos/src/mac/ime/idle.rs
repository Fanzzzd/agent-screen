use super::{CGEventSourceCounterForEventType, CGEventSourceSecondsSinceLastEventType};
use agent_screen_model::ime::resolve_user_idle;
use objc2_core_graphics::CGEventSourceStateID;
use std::time::Instant;

/// Recent Agent Screen posts kept as fallback when the input observer isn't
/// watching yet (e.g. before Accessibility is granted). Large enough that a
/// burst of notes cannot evict an active HID reset.
pub(super) const RECENT_POSTS: usize = 64;

/// Hardware HID gesture and tablet event types outside `real_input::watch`'s
/// tap mask (Rotate=18, BeginGesture=19, EndGesture=20, TabletPoint=23,
/// TabletProximity=24, Gesture=29, Magnify=30, Swipe=31). Agent Screen never
/// posts any of these, so their CoreGraphics per-type counters and idle
/// timers are completely immune to Agent Screen's own events.
const UNTAPPED_HID_TYPES: [u32; 8] = [18, 19, 20, 23, 24, 29, 30, 31];

/// Chronological ring of Agent Screen's most recent posts: when each was
/// noted and how long the user had been idle just before.
struct PostedHistory {
    entries: [Option<(Instant, f64)>; RECENT_POSTS],
    pub(super) len: usize,
}

impl PostedHistory {
    pub(super) const fn new() -> Self {
        Self {
            entries: [None; RECENT_POSTS],
            len: 0,
        }
    }

    pub(super) fn push(&mut self, at: Instant, before: f64) {
        if self.len == RECENT_POSTS {
            self.entries.copy_within(1.., 0);
            self.entries[RECENT_POSTS - 1] = Some((at, before));
        } else {
            self.entries[self.len] = Some((at, before));
            self.len += 1;
        }
    }

    fn snapshot(&self, now: Instant) -> ([(f64, f64); RECENT_POSTS], usize) {
        let mut out = [(0.0, 0.0); RECENT_POSTS];
        let mut n = 0;
        for entry in &self.entries[..self.len] {
            if let Some((at, before)) = *entry {
                out[n] = (now.saturating_duration_since(at).as_secs_f64(), before);
                n += 1;
            }
        }
        (out, n)
    }
}

static POSTED: parking_lot::Mutex<PostedHistory> = parking_lot::Mutex::new(PostedHistory::new());

fn raw_hid_idle() -> f64 {
    // SAFETY: plain enum and integer arguments; the call only reads the HID system's idle counters. `!0` is `kCGAnyInputEventType`.
    unsafe { CGEventSourceSecondsSinceLastEventType(CGEventSourceStateID::HIDSystemState, !0) }
}

/// Wrapping sum of CoreGraphics hardware event counters for untapped gesture
/// and tablet types. Agent Screen never posts these types, so any change is
/// genuine user input even 1 ms after an Agent Screen post.
pub(super) fn untapped_hid_counter() -> u64 {
    hid_count(&UNTAPPED_HID_TYPES)
}

/// How many events of `kinds` the hardware sent, wrapping.
pub(in crate::mac) fn hid_count(kinds: &[u32]) -> u64 {
    kinds.iter().fold(0u64, |acc, &kind| {
        // SAFETY: plain enum and integer arguments; the call only reads the HID system's event counter for `kind`.
        let count =
            unsafe { CGEventSourceCounterForEventType(CGEventSourceStateID::HIDSystemState, kind) };
        acc.wrapping_add(u64::from(count))
    })
}

/// Exact seconds since the user's last untapped trackpad gesture or tablet
/// event, completely unaffected by Agent Screen posts.
fn untapped_hid_idle() -> f64 {
    UNTAPPED_HID_TYPES
        .iter()
        .map(|&kind| {
            // SAFETY: plain enum and integer arguments; the call only reads the HID system's idle counters for `kind`.
            unsafe {
                CGEventSourceSecondsSinceLastEventType(CGEventSourceStateID::HIDSystemState, kind)
            }
        })
        .fold(f64::INFINITY, f64::min)
}

/// Compute the user's pre-post idle duration BEFORE a Keyboard Borrow key's
/// final lock-free Stop / user-touch check so acquiring `POSTED` and reading
/// CoreGraphics idle counters never run AFTER Stop was already checked.
pub(in crate::mac) fn prepare_post_idle() -> f64 {
    let history = POSTED.lock();
    let raw = raw_hid_idle();
    let now = Instant::now();
    let untapped = untapped_hid_idle();
    if let Some(tapped) = crate::mac::real_input::cached_observer_tapped_idle(raw) {
        tapped.min(untapped)
    } else {
        let (posts, n) = history.snapshot(now);
        let seen = crate::mac::real_input::last_seen_idle();
        resolve_user_idle(raw, seen, &posts[..n]).min(untapped)
    }
}

/// Record a pre-computed pre-post idle value in `POSTED` after posting.
pub(in crate::mac) fn commit_posted(idle: f64) {
    let mut history = POSTED.lock();
    history.push(Instant::now(), idle);
}

/// Note an event Agent Screen is about to post. Posted events reset the HID
/// idle timer as the user's do (ADR 0007), so `user_idle` tells them apart
/// when the input observer isn't watching yet.
pub(crate) fn note_posted() {
    let idle = prepare_post_idle();
    commit_posted(idle);
}

/// As `user_idle`, with no WindowServer call, for paths that only tidy up
/// after the user, such as the spares' tidy on the main thread. The tap's
/// latest check off the main thread vouches for the observer; an HID event
/// since that check counts unless Agent Screen posted it.
pub(crate) fn tidy_user_idle() -> f64 {
    let untapped = untapped_hid_idle();
    let history = POSTED.lock();
    // The timer first, then the posts' ages, as `user_idle` reads them: a
    // late timer read must not make the user's event match an older post.
    let raw = raw_hid_idle();
    let (posts, n) = history.snapshot(Instant::now());
    let posts = &posts[..n];
    let vouched = crate::mac::real_input::tidy_tapped_idle(raw);
    let observed = agent_screen_model::ime::min_idle(
        crate::mac::real_input::cached_observer_tapped_idle(raw),
        crate::mac::real_input::last_seen_idle(),
    );
    agent_screen_model::tap_health::tidy_idle(vouched, observed, raw, posts).min(untapped)
}

/// Seconds since the user last touched the keyboard, pointer, trackpad or
/// tablet. While the input observer watches, combines the observer's exact
/// tapped-input idle with CoreGraphics's contamination-free untapped gesture
/// and tablet idle, with zero post-dispatch heuristic. Only falls back to
/// `POSTED` when the observer isn't watching, capped by the last user event
/// it saw before it stopped.
pub(crate) fn user_idle() -> f64 {
    let raw = raw_hid_idle();
    let untapped = untapped_hid_idle();
    if let Some(tapped) = crate::mac::real_input::observer_tapped_idle(raw) {
        return tapped.min(untapped);
    }
    let history = POSTED.lock();
    let raw = raw_hid_idle();
    let now = Instant::now();
    let (posts, n) = history.snapshot(now);
    let seen = crate::mac::real_input::last_seen_idle();
    resolve_user_idle(raw, seen, &posts[..n]).min(untapped)
}
