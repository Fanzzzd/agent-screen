//! Agent actions and Viewer input as control messages on a `Wire`, and how far an action got.

use super::control::{
    ControlLookup, Wire, control, current_direct_touch, lookup, set_direct_touch,
    take_direct_touch, touch_message,
};
use super::{POINTER_ID_AGENT_FINGER, POINTER_ID_DIRECT_FINGER};
use crate::phone::{DirectInput, PhoneAction};
use agent_screen_model::phone::PhoneInfo;
use agent_screen_model::scrcpy::{self as proto, TouchAction};
use std::cell::Cell;
use std::time::Duration;

#[derive(Clone, Copy)]
struct DownFinger {
    point: (f64, f64),
    source: (u32, u32),
}

/// One action's view of a wire: whether any of its messages got through, and
/// where it left a finger down.
struct Tracked<'a, W: Wire> {
    wire: &'a W,
    sent: Cell<bool>,
    finger: Cell<Option<DownFinger>>,
}

impl<W: Wire> Wire for Tracked<'_, W> {
    fn send(&self, msg: &[u8]) -> Result<(), String> {
        self.wire.send(msg)?;
        self.sent.set(true);
        Ok(())
    }

    fn video_size(&self) -> (u32, u32) {
        self.wire.video_size()
    }

    fn next_clipboard_seq(&self) -> u64 {
        self.wire.next_clipboard_seq()
    }

    fn wait_clipboard_ack(&self, seq: u64) -> Result<(), String> {
        self.wire.wait_clipboard_ack(seq)
    }

    fn clipboard_settle(&self) -> Duration {
        self.wire.clipboard_settle()
    }

    fn touch(
        &self,
        action: TouchAction,
        point: (f64, f64),
        source: (u32, u32),
    ) -> Result<(), String> {
        self.send(&touch_message(
            POINTER_ID_AGENT_FINGER,
            action,
            self.position(point, source),
        ))?;
        self.finger
            .set((action != TouchAction::Up).then_some(DownFinger { point, source }));
        Ok(())
    }
}

// MARK: Input routing

/// Orient `source` (usually portrait `wm size`) to match the live `video`
/// frame's aspect orientation so orientation-dependent gestures such as
/// `scroll_to_swipe` stay centered on landscape screens instead of clamping
/// onto the bottom gesture bar. Falls back to `video` if `source` has a zero
/// dimension (e.g. `probe_size` failed during discovery).
fn orient_source(source: (u32, u32), video: (u32, u32)) -> (u32, u32) {
    let (vw, vh) = video;
    let (mut sw, mut sh) = source;
    if (sw == 0 || sh == 0) && vw > 0 && vh > 0 {
        return (vw, vh);
    }
    if sw > 0 && sh > 0 && vw > 0 && vh > 0 && (sw > sh) != (vw > vh) && sw != sh && vw != vh {
        std::mem::swap(&mut sw, &mut sh);
    }
    (sw, sh)
}

/// A Viewer pointer or scroll event through the live session of `info`,
/// validated against `expected_gen` before and after resolving the session so
/// a paused worker never delivers stale input to a replacement device at the
/// same serial. A touch press stays bound to the session and generation that
/// received `PointerDown` so a queued `PointerUp` lifts on that session rather
/// than a newly opened one.
pub(crate) fn dispatch_direct(
    info: &PhoneInfo,
    input: DirectInput,
    expected_gen: u64,
) -> Result<(), String> {
    let stale = || crate::phone::hub::route_generation(&info.id) != expected_gen;
    match input {
        DirectInput::PointerDown { .. } => {
            if stale() {
                return Err("the phone is no longer available".into());
            }
            let ctrl = control(&info.serial).ok_or("no live scrcpy session for this phone")?;
            if stale() {
                return Err("the phone is no longer available".into());
            }
            dispatch_direct_on(ctrl.as_ref(), info.screen_size, input)?;
            if !stale() {
                set_direct_touch(&info.serial, &ctrl, expected_gen);
            }
            Ok(())
        }
        DirectInput::PointerDrag { .. } => {
            if stale() {
                return Err("the phone is no longer available".into());
            }
            let ctrl = current_direct_touch(&info.serial, expected_gen)
                .ok_or("no active scrcpy touch session for this phone")?;
            if stale() {
                return Err("the phone is no longer available".into());
            }
            dispatch_direct_on(ctrl.as_ref(), info.screen_size, input)
        }
        DirectInput::PointerUp { .. } => {
            if stale() {
                return Ok(());
            }
            let Some(ctrl) = take_direct_touch(&info.serial, expected_gen) else {
                return Ok(());
            };
            if stale() {
                return Ok(());
            }
            dispatch_direct_on(ctrl.as_ref(), info.screen_size, input)
        }
        DirectInput::Scroll { .. } => {
            if stale() {
                return Err("the phone is no longer available".into());
            }
            let ctrl = control(&info.serial).ok_or("no live scrcpy session for this phone")?;
            if stale() {
                return Err("the phone is no longer available".into());
            }
            dispatch_direct_on(ctrl.as_ref(), info.screen_size, input)
        }
    }
}

fn dispatch_direct_on(
    wire: &impl Wire,
    source: (u32, u32),
    input: DirectInput,
) -> Result<(), String> {
    let source = orient_source(source, wire.video_size());
    match input {
        DirectInput::PointerDown { x, y, .. } => {
            wire.touch_with_pointer(POINTER_ID_DIRECT_FINGER, TouchAction::Down, (x, y), source)
        }
        DirectInput::PointerDrag { x, y } => {
            wire.touch_with_pointer(POINTER_ID_DIRECT_FINGER, TouchAction::Move, (x, y), source)
        }
        DirectInput::PointerUp { x, y, .. } => {
            wire.touch_with_pointer(POINTER_ID_DIRECT_FINGER, TouchAction::Up, (x, y), source)
        }
        DirectInput::Scroll { x, y, dx, dy, .. } => {
            // A Mac wheel delta in points; Android's wheel goes by notches,
            // about a line each. Content follows the fingers either way.
            let (h, v) = wheel_notches(dx, dy);
            if h == 0.0 && v == 0.0 {
                return Ok(());
            }
            wire.scroll((x, y), source, h, v)
        }
    }
}

/// Viewer wheel points to Android notches: 24 points a notch, content
/// following the fingers as on the Mac.
#[expect(
    clippy::cast_possible_truncation,
    reason = "a wheel delta of a few notches fits f32"
)]
fn wheel_notches(dx: f64, dy: f64) -> (f32, f32) {
    ((-dx / 24.0) as f32, (dy / 24.0) as f32)
}

/// How far an action got on the live session, which decides whether `adb`
/// may still run it.
#[derive(Debug, PartialEq)]
pub(crate) enum PerformOutcome {
    /// Nothing was tried: there is no live session, or the action needs
    /// `adb` (launching apps, URLs, Unicode text, a key with no Android code).
    Unavailable,
    /// Every message was sent.
    Done,
    /// The session failed before the phone got any of the action. `adb` can
    /// run all of it.
    FailedBeforeSend(String),
    /// The session failed after the phone got part of the action. Running it
    /// again through `adb` would repeat that part.
    PartialFailure(String),
    /// The action's text cannot be sent. No route can run it.
    Invalid(String),
}

/// Run `action` through the live session of `info` while `info.id` remains at
/// `expected_gen`.
pub(crate) fn perform(info: &PhoneInfo, action: &PhoneAction, expected_gen: u64) -> PerformOutcome {
    let stale = || crate::phone::hub::route_generation(&info.id) != expected_gen;
    if stale() {
        return PerformOutcome::Invalid("the phone is no longer available".into());
    }
    match lookup(&info.serial) {
        ControlLookup::Live(control) => {
            if stale() {
                return PerformOutcome::Invalid("the phone is no longer available".into());
            }
            let outcome = perform_on(control.as_ref(), info.screen_size, action);
            if matches!(outcome, PerformOutcome::FailedBeforeSend(_))
                && (control.is_revoked() || stale())
            {
                PerformOutcome::Invalid("the phone is no longer available".into())
            } else {
                outcome
            }
        }
        ControlLookup::Revoked => {
            PerformOutcome::Invalid("the phone is no longer available".into())
        }
        ControlLookup::None => {
            if stale() {
                PerformOutcome::Invalid("the phone is no longer available".into())
            } else {
                PerformOutcome::Unavailable
            }
        }
    }
}

fn perform_on(wire: &impl Wire, source: (u32, u32), action: &PhoneAction) -> PerformOutcome {
    let source = orient_source(source, wire.video_size());
    let gesture = match Gesture::of(action, source) {
        Ok(Some(gesture)) => gesture,
        Ok(None) => return PerformOutcome::Unavailable,
        Err(e) => return PerformOutcome::Invalid(e),
    };
    let tracked = Tracked {
        wire,
        sent: Cell::new(false),
        finger: Cell::new(None),
    };
    let Err(e) = gesture.run(&tracked, source) else {
        return PerformOutcome::Done;
    };
    if !tracked.sent.get() {
        return PerformOutcome::FailedBeforeSend(e);
    }
    // Lift a finger the action left down. A session that ended takes no more
    // messages, so this reaches the phone only when the failure left it alive.
    if let Some(finger) = tracked.finger.get()
        && let Err(lift_err) = wire.touch(TouchAction::Up, finger.point, finger.source)
    {
        tracing::debug!("scrcpy: cleanup finger-up after partial failure did not send: {lift_err}");
    }
    PerformOutcome::PartialFailure(e)
}

/// What a request asks of the live session, with every parameter checked
/// before the first message goes out.
#[derive(Debug, PartialEq)]
enum Gesture<'a> {
    Tap((f64, f64)),
    DoubleTap((f64, f64)),
    LongPress((f64, f64), Duration),
    Swipe {
        from: (f64, f64),
        to: (f64, f64),
        duration_ms: u64,
    },
    Key(u32),
    Text(&'a str),
    ClipboardPaste(&'a str),
}

impl<'a> Gesture<'a> {
    /// `Ok(None)` when the action needs `adb`, `Err` when its text cannot be
    /// sent.
    fn of(action: &'a PhoneAction, source: (u32, u32)) -> Result<Option<Self>, String> {
        Ok(Some(match action {
            PhoneAction::Tap(at) => Self::Tap(*at),
            PhoneAction::DoubleTap(at) => Self::DoubleTap(*at),
            PhoneAction::LongPress { at, duration_ms } => {
                let hold = duration_ms.unwrap_or(700).clamp(300, 5000);
                Self::LongPress(*at, Duration::from_millis(hold))
            }
            PhoneAction::Swipe {
                from,
                to,
                duration_ms,
            } => Self::Swipe {
                from: *from,
                to: *to,
                duration_ms: duration_ms.unwrap_or(300).clamp(50, 5000),
            },
            PhoneAction::Scroll(scroll) => {
                let (from, to, duration_ms) = scroll.to_swipe(5, source);
                Self::Swipe {
                    from,
                    to,
                    duration_ms,
                }
            }
            // `adb` names what is wrong with a key Android has no code for.
            PhoneAction::Key(key) => match key.android_keycode() {
                Some(code) => Self::Key(code),
                None => return Ok(None),
            },
            PhoneAction::Type(text) => {
                if text.is_empty() || proto::injectable_text(text) {
                    Self::Text(text)
                } else {
                    // Validate control chars before returning a gesture so
                    // invalid text fails cleanly instead of falling back to adb.
                    proto::validate_clipboard_text(text)?;
                    Self::ClipboardPaste(text)
                }
            }
            PhoneAction::LaunchApp(_) | PhoneAction::OpenUrl(_) | PhoneAction::ListApps => {
                return Ok(None);
            }
        }))
    }

    fn run(&self, wire: &impl Wire, source: (u32, u32)) -> Result<(), String> {
        match *self {
            Self::Tap(p) => wire.tap(p, source),
            Self::DoubleTap(p) => {
                wire.tap(p, source)?;
                std::thread::sleep(Duration::from_millis(60));
                wire.tap(p, source)
            }
            Self::LongPress(p, hold) => wire.long_press(p, hold, source),
            Self::Swipe {
                from,
                to,
                duration_ms,
            } => wire.swipe(from, to, duration_ms, source),
            Self::Key(code) => wire.key(code),
            Self::Text(text) => wire.text(text),
            Self::ClipboardPaste(text) => wire.paste_text(text),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::phone::scrcpy::SWIPE_STEP_MS;
    use agent_screen_model::phone::{PhoneKey, ScrollDirection};
    use agent_screen_model::phone_action::{Scroll, scroll_to_swipe};

    #[test]
    fn wheel_follows_the_fingers() {
        // Fingers moving down on the trackpad (positive dy) reveal content
        // above: Android's positive vertical scroll.
        assert_eq!(wheel_notches(0.0, 48.0), (-0.0, 2.0));
        assert_eq!(wheel_notches(24.0, 0.0), (-1.0, 0.0));
    }

    const SCREEN: (u32, u32) = (1080, 2400);
    const TOUCH_UP: u8 = TouchAction::Up as u8;

    /// A wire that refuses its `fail_at`th message, counted from 1 (0 takes
    /// them all). `ends` refuses every later one too, as a session that ended
    /// does.
    struct TestWire {
        fail_at: usize,
        ends: bool,
        video: (u32, u32),
        attempts: Cell<usize>,
        sent: std::cell::RefCell<Vec<Vec<u8>>>,
    }

    impl TestWire {
        fn failing_at(fail_at: usize) -> Self {
            Self {
                fail_at,
                ends: true,
                video: SCREEN,
                attempts: Cell::new(0),
                sent: std::cell::RefCell::default(),
            }
        }

        fn with_video(video: (u32, u32)) -> Self {
            Self {
                video,
                ..Self::failing_at(0)
            }
        }

        fn sent(&self) -> usize {
            self.sent.borrow().len()
        }
    }

    impl Wire for TestWire {
        fn send(&self, msg: &[u8]) -> Result<(), String> {
            let n = self.attempts.get() + 1;
            self.attempts.set(n);
            if self.fail_at != 0 && (n == self.fail_at || (self.ends && n > self.fail_at)) {
                return Err("test wire refused the message".into());
            }
            self.sent.borrow_mut().push(msg.to_vec());
            Ok(())
        }

        fn video_size(&self) -> (u32, u32) {
            self.video
        }
    }

    fn scroll(at: Option<(f64, f64)>, direction: ScrollDirection, amount: u32) -> PhoneAction {
        PhoneAction::Scroll(Scroll {
            at,
            direction,
            amount: Some(amount),
        })
    }

    /// One complete action of each kind the live session runs, with the
    /// number of messages it takes.
    fn complete_actions() -> Vec<(PhoneAction, usize)> {
        let at = (540.0, 1200.0);
        let swipe_messages =
            |ms| proto::swipe_points((0.0, 0.0), (1.0, 1.0), ms, SWIPE_STEP_MS).len() + 1;
        let scroll_ms = scroll_to_swipe(Some(at), ScrollDirection::Down, 1, SCREEN).2;
        vec![
            (PhoneAction::Tap(at), 2),
            (PhoneAction::DoubleTap(at), 4),
            (
                PhoneAction::LongPress {
                    at,
                    duration_ms: Some(300),
                },
                2,
            ),
            (
                PhoneAction::Swipe {
                    from: (540.0, 1800.0),
                    to: at,
                    duration_ms: Some(50),
                },
                swipe_messages(50),
            ),
            (
                scroll(Some(at), ScrollDirection::Down, 1),
                swipe_messages(scroll_ms),
            ),
            (PhoneAction::Key(PhoneKey::Home), 2),
            (PhoneAction::Type("x".repeat(650)), 3),
        ]
    }

    #[test]
    fn an_action_whose_messages_all_go_out_is_done() {
        for (action, messages) in complete_actions() {
            let wire = TestWire::failing_at(0);
            assert_eq!(
                perform_on(&wire, SCREEN, &action),
                PerformOutcome::Done,
                "{:?}",
                action.kind()
            );
            assert_eq!(wire.sent(), messages, "{:?}", action.kind());
        }
    }

    #[test]
    fn a_failure_on_the_first_message_leaves_the_action_to_adb() {
        for (action, _) in complete_actions() {
            let wire = TestWire::failing_at(1);
            assert!(
                matches!(
                    perform_on(&wire, SCREEN, &action),
                    PerformOutcome::FailedBeforeSend(_)
                ),
                "{:?}",
                action.kind()
            );
            assert_eq!(wire.sent(), 0, "{:?}", action.kind());
        }
    }

    #[test]
    fn a_failure_after_the_first_message_is_partial() {
        for (action, messages) in complete_actions() {
            for fail_at in [2, messages] {
                let wire = TestWire::failing_at(fail_at);
                assert!(
                    matches!(
                        perform_on(&wire, SCREEN, &action),
                        PerformOutcome::PartialFailure(_)
                    ),
                    "{:?} failing at message {fail_at}",
                    action.kind()
                );
                assert_eq!(wire.sent(), fail_at - 1, "{:?}", action.kind());
            }
        }
    }

    #[test]
    fn text_over_one_message_fails_partway_between_chunks() {
        let req = PhoneAction::Type("x".repeat(301));
        let wire = TestWire::failing_at(2);
        assert!(matches!(
            perform_on(&wire, SCREEN, &req),
            PerformOutcome::PartialFailure(_)
        ));
        assert_eq!(
            *wire.sent.borrow(),
            vec![proto::inject_text(&"x".repeat(300))]
        );
    }

    #[test]
    fn scroll_without_a_coordinate_takes_the_screen_middle() {
        let wire = TestWire::failing_at(0);
        let action = scroll(None, ScrollDirection::Up, 1);
        assert_eq!(perform_on(&wire, SCREEN, &action), PerformOutcome::Done);
    }

    #[test]
    fn actions_only_adb_runs_are_unavailable() {
        let cases = [
            PhoneAction::LaunchApp("com.a".into()),
            PhoneAction::OpenUrl("https://a".into()),
            PhoneAction::ListApps,
        ];
        for action in cases {
            let wire = TestWire::failing_at(0);
            assert_eq!(
                perform_on(&wire, SCREEN, &action),
                PerformOutcome::Unavailable,
                "{action:?}"
            );
            assert_eq!(wire.attempts.get(), 0, "{action:?}");
        }
    }

    #[test]
    fn unicode_text_uses_scrcpy_clipboard_paste() {
        let wire = TestWire::failing_at(0);
        let req = PhoneAction::Type("你好，世界".into());
        assert_eq!(perform_on(&wire, SCREEN, &req), PerformOutcome::Done);
        assert_eq!(
            *wire.sent.borrow(),
            vec![proto::set_clipboard(
                proto::CLIPBOARD_SEQUENCE_INVALID,
                true,
                "你好，世界"
            )]
        );

        let bad = PhoneAction::Type("bad\u{0000}nul".into());
        assert!(matches!(
            perform_on(&TestWire::failing_at(0), SCREEN, &bad),
            PerformOutcome::Invalid(_)
        ));
    }

    #[test]
    fn a_finger_left_down_lifts_when_the_wire_still_takes_messages() {
        let long_press = PhoneAction::LongPress {
            at: (540.0, 1200.0),
            duration_ms: Some(300),
        };
        // The lift fails once and the session lives: one more lift goes out.
        let wire = TestWire {
            ends: false,
            ..TestWire::failing_at(2)
        };
        assert!(matches!(
            perform_on(&wire, SCREEN, &long_press),
            PerformOutcome::PartialFailure(_)
        ));
        let actions: Vec<u8> = wire.sent.borrow().iter().map(|m| m[1]).collect();
        assert_eq!(actions, vec![TouchAction::Down as u8, TOUCH_UP]);

        // A session that ended takes nothing more.
        let wire = TestWire::failing_at(2);
        assert!(matches!(
            perform_on(&wire, SCREEN, &long_press),
            PerformOutcome::PartialFailure(_)
        ));
        assert_eq!(wire.sent(), 1);

        // Between a double tap's taps no finger is down: nothing to lift.
        let double_tap = PhoneAction::DoubleTap((540.0, 1200.0));
        let wire = TestWire {
            ends: false,
            ..TestWire::failing_at(3)
        };
        assert!(matches!(
            perform_on(&wire, SCREEN, &double_tap),
            PerformOutcome::PartialFailure(_)
        ));
        assert_eq!(wire.sent(), 2);
    }

    #[test]
    fn landscape_scroll_centers_on_video_frame() {
        // Portrait `wm size` (1080x2400) while phone is rotated landscape (1080x488).
        let wire = TestWire::with_video((1080, 488));
        let req = scroll(None, ScrollDirection::Down, 5);
        assert_eq!(perform_on(&wire, (1080, 2400), &req), PerformOutcome::Done);
        let msgs = wire.sent.borrow();
        assert!(msgs.len() >= 2);
        let decode_pos = |m: &[u8]| {
            let x = i32::from_be_bytes([m[10], m[11], m[12], m[13]]);
            let y = i32::from_be_bytes([m[14], m[15], m[16], m[17]]);
            let w = u16::from_be_bytes([m[18], m[19]]);
            let h = u16::from_be_bytes([m[20], m[21]]);
            (x, y, w, h)
        };
        let (dx, dy, dw, dh) = decode_pos(msgs.first().unwrap());
        let (ux, uy, uw, uh) = decode_pos(msgs.last().unwrap());
        assert_eq!((dw, dh), (1080, 488));
        assert_eq!((uw, uh), (1080, 488));
        // Centered horizontally at 540 (not 243) and safely above the bottom gesture bar (not 487).
        assert_eq!(dx, 540);
        assert_eq!(ux, 540);
        assert!(
            (260..=360).contains(&dy),
            "expected centered start y in landscape, got {dy}"
        );
        assert!(
            (120..=240).contains(&uy),
            "expected centered end y in landscape, got {uy}"
        );
        assert!(uy < dy);
        // Zero source dimensions fall back to live video size.
        assert_eq!(orient_source((0, 0), (1080, 488)), (1080, 488));
    }

    #[test]
    fn direct_and_agent_touches_use_distinct_pointer_ids() {
        let wire = TestWire::failing_at(0);
        dispatch_direct_on(
            &wire,
            SCREEN,
            DirectInput::PointerDown {
                x: 200.0,
                y: 400.0,
                click_count: 1,
            },
        )
        .unwrap();
        dispatch_direct_on(
            &wire,
            SCREEN,
            DirectInput::PointerDrag { x: 220.0, y: 420.0 },
        )
        .unwrap();
        dispatch_direct_on(
            &wire,
            SCREEN,
            DirectInput::PointerUp {
                x: 220.0,
                y: 420.0,
                click_count: 1,
            },
        )
        .unwrap();
        let tap = PhoneAction::Tap((540.0, 1200.0));
        assert_eq!(perform_on(&wire, SCREEN, &tap), PerformOutcome::Done);

        let msgs = wire.sent.borrow();
        assert_eq!(msgs.len(), 5);
        let ptr_id = |m: &[u8]| u64::from_be_bytes(m[2..10].try_into().unwrap());
        let direct_ids: Vec<u64> = msgs[..3].iter().map(|m| ptr_id(m)).collect();
        let agent_ids: Vec<u64> = msgs[3..].iter().map(|m| ptr_id(m)).collect();
        assert_eq!(direct_ids, vec![POINTER_ID_DIRECT_FINGER; 3]);
        assert_eq!(agent_ids, vec![POINTER_ID_AGENT_FINGER; 2]);
        assert_ne!(POINTER_ID_DIRECT_FINGER, POINTER_ID_AGENT_FINGER);
        assert_ne!(POINTER_ID_DIRECT_FINGER, proto::POINTER_ID_MOUSE);
        assert_ne!(POINTER_ID_AGENT_FINGER, proto::POINTER_ID_MOUSE);
    }

    #[test]
    fn revoked_generation_blocks_direct_and_perform_on_replacement_session() {
        use super::super::control::{Control, register, unregister};
        use crate::phone::ScrollPhase;
        use agent_screen_model::phone::{PhonePlatform, PhoneRoute};
        use std::io::Read;
        use std::net::{TcpListener, TcpStream};
        use std::sync::Arc;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let client = TcpStream::connect(addr).unwrap();
        let (mut peer, _) = listener.accept().unwrap();
        peer.set_nonblocking(true).unwrap();

        let serial = "test-revoked-gen-replacement";
        let info = PhoneInfo {
            id: format!("android:{serial}"),
            serial: serial.into(),
            platform: PhonePlatform::Android,
            route: PhoneRoute::Adb,
            name: "Pixel".into(),
            os_version: None,
            screen_size: SCREEN,
            available: true,
            status_note: None,
            is_physical: true,
        };
        let gen0 = crate::phone::hub::route_generation(&info.id);
        crate::phone::hub::revoke_route_generation(&info.id);

        let replacement = Arc::new(Control::new(
            serial.into(),
            client,
            SCREEN,
            1,
            Arc::new(|| false),
        ));
        assert!(register(&replacement, || true));

        assert!(
            dispatch_direct(
                &info,
                DirectInput::PointerDown {
                    x: 200.0,
                    y: 400.0,
                    click_count: 1,
                },
                gen0,
            )
            .is_err()
        );
        assert!(
            dispatch_direct(
                &info,
                DirectInput::Scroll {
                    x: 200.0,
                    y: 400.0,
                    dx: 0.0,
                    dy: 48.0,
                    phase: ScrollPhase::Changed,
                },
                gen0,
            )
            .is_err()
        );
        assert!(matches!(
            perform(&info, &PhoneAction::Tap((200.0, 400.0)), gen0),
            PerformOutcome::Invalid(_)
        ));

        let mut buf = [0u8; 16];
        let err = peer.read(&mut buf).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::WouldBlock);

        unregister(&replacement);
    }
}
