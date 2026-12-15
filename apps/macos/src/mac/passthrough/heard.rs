//! What others hear of the user's native input through Passthrough: a
//! Takeover's watch for Done Signals (ADR 0027) hears presses, motion,
//! scrolls and keys, with the buttons held; the shell hears which app the
//! user's press reached, so only that app may come forward by it.

use super::os::Os;
use super::{Activated, Press, STILL_THERE, Shared, WAKE, enabled, shared};
use crate::model::DisplayId;
use agent_screen_model::passthrough::{Activity, Holder, Point, State};
use objc2_core_graphics::{CGEvent, CGEventField, CGEventType};
use std::sync::{Arc, LazyLock, OnceLock, mpsc};
use std::time::Instant;

/// The activity a tapped event is, None for one the watch ignores.
pub(super) fn activity(kind: CGEventType, cg: &CGEvent) -> Option<Activity> {
    use CGEventType as T;
    let button = || {
        u32::try_from(CGEvent::integer_value_field(
            Some(cg),
            CGEventField::MouseEventButtonNumber,
        ))
        .unwrap_or(2)
    };
    Some(match kind {
        T::MouseMoved | T::LeftMouseDragged | T::RightMouseDragged | T::OtherMouseDragged => {
            Activity::Motion
        }
        T::LeftMouseDown => Activity::Down(0),
        T::RightMouseDown => Activity::Down(1),
        T::OtherMouseDown => Activity::Down(button()),
        T::LeftMouseUp => Activity::Up(0),
        T::RightMouseUp => Activity::Up(1),
        T::OtherMouseUp => Activity::Up(button()),
        T::ScrollWheel => Activity::Scroll,
        T::KeyDown | T::KeyUp | T::FlagsChanged => Activity::Key,
        _ => return None,
    })
}

/// While On: the watch of the display hears `activity`, and a press is
/// noted for `user_activated`.
pub(super) fn heard(os: &mut impl Os, s: &mut Shared, activity: Activity, now: Instant) {
    let State::On { display, .. } = s.state else {
        return;
    };
    if let Activity::Down(_) = activity
        && let Some(point) = s.display_point
    {
        s.pressed = Some(Press {
            at: now,
            display,
            point,
        });
        WAKE.notify_all();
    }
    if let Some(held) = s.reporter.note(activity, now) {
        os.report(display, held, now);
    }
}

/// A key can belong to any display until focus resolves. A pointer event
/// only blocks its own display. Resume and registration share this lock.
#[derive(Default)]
struct Pending {
    keys: usize,
    pointers: std::collections::HashMap<DisplayId, usize>,
}

static PENDING: LazyLock<parking_lot::Mutex<Pending>> = LazyLock::new(Default::default);

#[derive(Debug)]
pub(crate) struct PendingInput(Option<DisplayId>);

impl PendingInput {
    fn key() -> Arc<Self> {
        PENDING.lock().keys += 1;
        Arc::new(Self(None))
    }

    pub(super) fn pointer(display: DisplayId) -> Self {
        *PENDING.lock().pointers.entry(display).or_default() += 1;
        Self(Some(display))
    }
}

impl Drop for PendingInput {
    fn drop(&mut self) {
        let mut pending = PENDING.lock();
        if let Some(display) = self.0 {
            if let Some(count) = pending.pointers.get_mut(&display) {
                *count -= 1;
                if *count == 0 {
                    pending.pointers.remove(&display);
                }
            }
        } else {
            pending.keys -= 1;
        }
    }
}

pub(crate) fn with_resolved_input<T>(display: DisplayId, resume: impl FnOnce() -> T) -> Option<T> {
    let pending = PENDING.lock();
    (pending.keys == 0 && !pending.pointers.contains_key(&display)).then(resume)
}

struct Key {
    pid: i32,
    at: Instant,
    pending: Arc<PendingInput>,
}

static KEYS: OnceLock<mpsc::Sender<Key>> = OnceLock::new();

/// AX can take 100 ms. Query off the HID and cursor recovery threads.
/// A burst from one process needs only its latest timestamp, whose ticket
/// remains outstanding while the earlier tickets drop.
pub(super) fn install_keys() {
    let (tx, rx) = mpsc::channel::<Key>();
    let worker = std::thread::Builder::new()
        .name("passthrough-keys".into())
        .spawn(move || {
            while let Ok(first) = rx.recv() {
                let mut batch = std::collections::HashMap::from([(first.pid, first)]);
                for next in rx.try_iter().take(64) {
                    batch.insert(next.pid, next);
                }
                for event in batch.into_values() {
                    let focused = match crate::mac::ax::read_focused_window_id(event.pid) {
                        Ok(Some(id)) => crate::mac::cg::window_bounds(id)
                            .map_or(Focus::Unknown, |frame| Focus::Window(frame.mid())),
                        Ok(None) => Focus::None,
                        Err(_) => Focus::Unknown,
                    };
                    report_key(event, focused);
                }
            }
        });
    match worker {
        Ok(_) => {
            KEYS.set(tx).ok();
        }
        Err(error) => tracing::warn!("passthrough: no keyboard focus worker: {error}"),
    }
}

fn report_key(event: Key, focused: Focus) {
    let Key { at, pending, .. } = event;
    let display = match key(&shared(), focused) {
        KeyTarget::Display(id) => Some(id),
        KeyTarget::Elsewhere => return,
        KeyTarget::Unknown => None,
    };
    crate::mac::native::main_async(move || {
        crate::mac::native::send(crate::mac::native::Native::PassthroughKey {
            display,
            at,
            pending,
        });
    });
}

pub(super) fn note_key(at: Instant) {
    let pending = PendingInput::key();
    let Some(pid) = crate::mac::input::front() else {
        return;
    };
    if pid == crate::num::own_pid() {
        return;
    }
    {
        let s = shared();
        if !s.displays.values().any(|h| *h == Holder::Takeover) && s.entered != Some(Holder::Live) {
            return;
        }
    }
    let event = Key { pid, at, pending };
    let unsent = match KEYS.get() {
        Some(tx) => match tx.send(event) {
            Ok(()) => return,
            Err(error) => error.0,
        },
        None => event,
    };
    report_key(unsent, Focus::Unknown);
}

#[derive(Clone, Copy)]
pub(super) enum Focus {
    Window((f64, f64)),
    None,
    Unknown,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum KeyTarget {
    Display(DisplayId),
    Elsewhere,
    Unknown,
}

/// A process can have windows on several displays. A prior click gives
/// no evidence about which one takes a key after a focus change.
pub(super) fn key(s: &Shared, focused: Focus) -> KeyTarget {
    match focused {
        Focus::Window(mid) => s
            .displays
            .keys()
            .copied()
            .find(|&id| (s.bounds)(id).contains(mid))
            .map_or(KeyTarget::Elsewhere, KeyTarget::Display),
        Focus::None => KeyTarget::Elsewhere,
        Focus::Unknown => KeyTarget::Unknown,
    }
}

/// The topmost window's app at `point` on the display, Agent Screen's own
/// left out. Blocking: the window list.
fn app_at(point: Point) -> Option<i32> {
    let me = crate::num::own_pid();
    crate::mac::cg::on_screen_windows()
        .into_iter()
        .filter(|w| w.target.pid != me && w.alpha > 0.0)
        .find(|w| w.bounds.contains((point.x, point.y)))
        .map(|w| w.target.pid)
}

/// Find the app the user's latest press reached, outside the lock: the
/// watch does it soon after the press, `user_activated` at once if the
/// watch hasn't yet.
pub(super) fn resolve_press() {
    let Some(press) = shared().pressed else {
        return;
    };
    let pid = app_at(press.point);
    let mut s = shared();
    if s.pressed != Some(press) {
        return;
    }
    s.pressed = None;
    s.activated = pid.map(|pid| Activated { at: press.at, pid });
    if let Some(pid) = pid {
        tracing::debug!(
            "passthrough: the user's press on display {} reached pid {pid}",
            press.display
        );
    }
}

/// Whether `pid` is the app the user's press through Passthrough reached
/// in the last `STILL_THERE`: it came to the front by their own click,
/// and needs neither the front given back nor a reminder of where it is.
/// Any other app, an agent's on another display included, gets both.
/// Blocking: may read the window list.
pub(crate) fn user_activated(pid: i32) -> bool {
    if !enabled() {
        return false;
    }
    resolve_press();
    is_activated(&shared(), pid, Instant::now())
}

pub(super) fn is_activated(s: &Shared, pid: i32, now: Instant) -> bool {
    s.activated
        .is_some_and(|a| a.pid == pid && now.saturating_duration_since(a.at) < STILL_THERE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_screen_model::takeover_end::{Departure, IDLE_DONE, Refused, Watch};
    use std::time::Duration;

    static TEST_INPUT: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

    #[test]
    fn the_first_press_blocks_resume_while_window_server_is_still_answering() {
        let _test = TEST_INPUT.lock();
        let mut s = super::super::tests::shared_with(Holder::Takeover);
        let display = s.picture.expect("viewer").display;
        let mut watch = Watch::default();
        let t = Instant::now();
        watch.input(t);
        let now = t + IDLE_DONE;
        let id = watch.current(now).expect("idle").id;
        assert_eq!(s.state, State::Off);
        let (_, old, pending) = super::super::tap::reserve_pointer(&s, CGEventType::LeftMouseDown);
        assert_eq!(old, s.picture);
        // Pause before the first frame lookup returns, while Core tries
        // to resume the idle display on another thread.
        let attempt = || with_resolved_input(display, || watch.may_resume(id, now));
        std::thread::scope(|scope| {
            assert_eq!(scope.spawn(attempt).join().expect("resume"), None);
        });
        s.picture = None;
        drop(pending);
        assert!(attempt().is_some_and(|result| result.is_ok()));
    }

    #[test]
    fn pointer_input_blocks_idle_resume_until_core_consumes_the_report() {
        let _test = TEST_INPUT.lock();
        for held in [false, true] {
            let mut watch = Watch::default();
            let t = Instant::now();
            watch.input(t);
            let at = t + IDLE_DONE;
            let id = watch.current(at).expect("idle").id;
            assert!(watch.may_resume(id, at).is_ok());
            let tapped = PendingInput::pointer(901);
            assert_eq!(with_resolved_input(901, || watch.may_resume(id, at)), None);
            let queued = super::super::os::pointer_report(901, held, at);
            drop(tapped);
            // The app has received the input. Core has not run yet.
            assert_eq!(with_resolved_input(901, || watch.may_resume(id, at)), None);
            assert_eq!(with_resolved_input(902, || 1), Some(1));
            let crate::mac::native::Native::PassthroughPointer {
                at, held, pending, ..
            } = queued
            else {
                unreachable!("pointer report")
            };
            watch.press(at, held);
            drop(pending);
            assert_eq!(
                with_resolved_input(901, || watch.may_resume(id, at)),
                Some(Err(Refused::NoSignal))
            );
            assert_eq!(watch.current(at + IDLE_DONE).is_none(), held);
        }
    }

    #[test]
    fn resume_waits_for_focus_and_for_core_to_consume_the_key() {
        let _test = TEST_INPUT.lock();
        let mut watch = Watch::default();
        let left = Instant::now();
        watch.viewer_left(left, Departure::Switched);
        let id = watch.current(left).expect("switch").id;
        let at = left + Duration::from_secs(1);
        let later = at + Duration::from_secs(6);
        assert!(watch.may_resume(id, later).is_ok());
        let focus = PendingInput::key();
        let next = PendingInput::key();
        assert_eq!(
            with_resolved_input(888, || watch.may_resume(id, later)),
            None
        );
        drop(focus);
        // The focus worker has sent its report, still queued on the main thread.
        assert_eq!(
            with_resolved_input(888, || watch.may_resume(id, later)),
            None
        );
        watch.native_key(at);
        drop(next);
        assert_eq!(
            with_resolved_input(888, || watch.may_resume(id, later)),
            Some(Err(Refused::NoSignal))
        );
    }
}
