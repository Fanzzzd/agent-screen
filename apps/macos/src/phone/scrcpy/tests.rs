//! Live scrcpy sessions on connected phones, run by hand (`--ignored`).

use super::control::Wire;
use super::{Session, is_live};
use crate::phone::android;
use agent_screen_model::scrcpy::TouchAction;
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferGetPixelFormatType, kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
};
use parking_lot::Mutex;
use std::ffi::c_void;
use std::io::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Report a line on stdout; the test runs with `--nocapture`.
macro_rules! say {
    ($($arg:tt)*) => {
        writeln!(std::io::stdout(), $($arg)*).expect("write to stdout")
    };
}

/// Streams each phone in `AGENTSCREEN_SCRCPY_SERIALS` (comma-separated),
/// measures frame rate and input latency, and checks the teardown:
/// `AGENTSCREEN_SCRCPY_SERIALS=8C9X1L66Y,emulator-5640 cargo test -p
/// agent-screen scrcpy::tests::live -- --ignored --nocapture`.
#[test]
#[ignore = "needs connected Android phones"]
fn live() {
    let Ok(serials) = std::env::var("AGENTSCREEN_SCRCPY_SERIALS") else {
        writeln!(
            std::io::stderr(),
            "SKIP AGENTSCREEN_SCRCPY_SERIALS is not set"
        )
        .expect("write to stderr");
        return;
    };
    for serial in serials.split(',').filter(|s| !s.is_empty()) {
        live_one(serial);
    }
}

/// Frame arrival times, and how many frames were not `IOSurface` 420f.
#[derive(Default)]
struct Frames {
    arrivals: Mutex<Vec<Instant>>,
    bad: AtomicU64,
}

fn live_one(serial: &str) {
    let size = android::probe_size(serial).expect("wm size");
    let frames: Arc<Frames> = Arc::default();
    let session = start(serial, size, &frames);
    let control = session.control().clone();
    scroll_rate(serial, size, &session);
    input_latency(serial, size, &frames.arrivals);
    control.key(3).ok(); // HOME
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        frames.bad.load(Ordering::Relaxed),
        0,
        "a frame was not IOSurface 420f"
    );
    assert!(is_live(serial));

    let t = Instant::now();
    drop(control);
    drop(session);
    say!("{serial}: teardown {} ms", t.elapsed().as_millis());
    assert!(!is_live(serial));
    std::thread::sleep(Duration::from_millis(500));
    let forwards = android::adb(serial, &["forward", "--list"], Duration::from_secs(3))
        .map(|o| String::from_utf8_lossy(&o).into_owned())
        .unwrap_or_default();
    assert!(
        !forwards.contains("scrcpy_"),
        "leftover forward on {serial}: {forwards}"
    );
    let ps = android::adb(
        serial,
        &["shell", "ps", "-A", "-o", "PID,ARGS"],
        Duration::from_secs(5),
    )
    .map(|o| String::from_utf8_lossy(&o).into_owned())
    .unwrap_or_default();
    assert!(
        !ps.contains("com.genymobile.scrcpy"),
        "leftover server on {serial}: {ps}"
    );
    say!("{serial}: no leftover forward or server process");
}

/// Start a session on `serial` and wait for its first decoded frame.
fn start(serial: &str, size: (u32, u32), frames: &Arc<Frames>) -> Session {
    let started = Instant::now();
    let session = {
        let frames = frames.clone();
        Session::start(
            serial,
            0,
            || false,
            Arc::new(|| false),
            move |pb| {
                // SAFETY: `pb` is a live pixel buffer for the whole callback.
                let surface = unsafe { CVPixelBufferGetIOSurface(&raw const *pb) };
                let ok = CVPixelBufferGetPixelFormatType(&pb)
                    == kCVPixelFormatType_420YpCbCr8BiPlanarFullRange
                    && !surface.is_null();
                if !ok {
                    frames.bad.fetch_add(1, Ordering::Relaxed);
                }
                frames.arrivals.lock().push(Instant::now());
            },
        )
        .expect("scrcpy session")
    };
    let connect = started.elapsed();
    while session.frames() == 0 && started.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(5));
    }
    let first = started.elapsed();
    let video = session.control().video_size();
    say!(
        "{serial}: connected in {} ms, first frame at {} ms, video {}x{}, screen {}x{}",
        connect.as_millis(),
        first.as_millis(),
        video.0,
        video.1,
        size.0,
        size.1
    );
    assert!(session.frames() > 0, "no decoded frame");
    session
}

/// Frame rate while a list scrolls: Settings, swiped up and down.
fn scroll_rate(serial: &str, size: (u32, u32), session: &Session) {
    // The server woke the screen; an insecure keyguard steps aside.
    android::adb(
        serial,
        &["shell", "wm", "dismiss-keyguard"],
        Duration::from_secs(5),
    )
    .ok();
    android::adb(
        serial,
        &["shell", "am", "start", "-a", "android.settings.SETTINGS"],
        Duration::from_secs(5),
    )
    .expect("open settings");
    std::thread::sleep(Duration::from_millis(1200));
    let (width, height) = (f64::from(size.0), f64::from(size.1));
    let (low, high) = ((width * 0.5, height * 0.75), (width * 0.5, height * 0.3));
    let control = session.control();
    let before = session.frames();
    let t0 = Instant::now();
    for i in 0..6 {
        let (from, to) = if i % 2 == 0 { (low, high) } else { (high, low) };
        control.swipe(from, to, 400, size).expect("swipe");
        std::thread::sleep(Duration::from_millis(100));
    }
    let secs = t0.elapsed().as_secs_f64();
    let decoded = u32::try_from(session.frames() - before).unwrap();
    let fps = f64::from(decoded) / secs;
    say!(
        "{serial}: {:.1} FPS decoded over {secs:.1} s of scrolling",
        fps
    );
}

/// Wait until no frame has arrived for 400 ms; the frame count then.
fn quiet(arrivals: &Mutex<Vec<Instant>>) -> usize {
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        let last = arrivals.lock().last().copied();
        if last.is_none_or(|t| t.elapsed() > Duration::from_millis(400))
            || Instant::now() > deadline
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    arrivals.lock().len()
}

/// Milliseconds from `t` to frame `n`, if it arrives within 2 s.
fn next_frame(arrivals: &Mutex<Vec<Instant>>, n: usize, t: Instant) -> Option<u64> {
    let deadline = Instant::now() + Duration::from_secs(2);
    while arrivals.lock().len() == n && Instant::now() < deadline {
        std::thread::sleep(Duration::from_micros(500));
    }
    arrivals
        .lock()
        .get(n)
        .map(|at| u64::try_from(at.duration_since(t).as_millis()).unwrap())
}

/// Input round trip: a touch move to the first frame it causes, each probe
/// starting from a still screen, against `adb shell input swipe`.
fn input_latency(serial: &str, size: (u32, u32), arrivals: &Mutex<Vec<Instant>>) {
    let control = super::control::control(serial).expect("live control");
    let (width, height) = (f64::from(size.0), f64::from(size.1));
    let x = width * 0.5;
    let (y0, y1) = (height * 0.6, height * 0.5);
    let mut scrcpy_ms = Vec::new();
    let mut send_us = Vec::new();
    for _ in 0..8 {
        let n = quiet(arrivals);
        let t = Instant::now();
        control.touch(TouchAction::Down, (x, y0), size).unwrap();
        send_us.push(u64::try_from(t.elapsed().as_micros()).unwrap());
        // A finger keeps moving, once a frame, until the picture follows.
        let mut y = y0;
        let deadline = t + Duration::from_secs(2);
        while arrivals.lock().len() == n && Instant::now() < deadline {
            y = (y - 6.0).max(y1);
            control.touch(TouchAction::Move, (x, y), size).unwrap();
            std::thread::sleep(Duration::from_millis(8));
        }
        scrcpy_ms.extend(next_frame(arrivals, n, t));
        // Hold still before lifting, so the list doesn't fling.
        std::thread::sleep(Duration::from_millis(300));
        control.touch(TouchAction::Up, (x, y), size).unwrap();
    }
    // The same with `adb shell input swipe`, the old path.
    let mut adb_ms = Vec::new();
    for _ in 0..4 {
        let args: Vec<String> = vec![
            "shell".to_string(),
            "input".into(),
            "swipe".into(),
            format!("{:.0}", x.trunc()),
            format!("{:.0}", y0.trunc()),
            format!("{:.0}", x.trunc()),
            format!("{:.0}", y1.trunc()),
            format!("{:.0}", (height * 0.1 / 0.75).trunc()),
        ];
        let n = quiet(arrivals);
        let t = Instant::now();
        let handle = {
            let serial = serial.to_string();
            std::thread::spawn(move || {
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                android::adb(&serial, &args, Duration::from_secs(5))
            })
        };
        adb_ms.extend(next_frame(arrivals, n, t));
        handle.join().unwrap().unwrap();
    }
    scrcpy_ms.sort_unstable();
    adb_ms.sort_unstable();
    send_us.sort_unstable();
    say!(
        "{serial}: input to frame, scrcpy median {} ms {:?}; adb input median {} ms {:?}; send median {} us",
        scrcpy_ms.get(scrcpy_ms.len() / 2).copied().unwrap_or(0),
        scrcpy_ms,
        adb_ms.get(adb_ms.len() / 2).copied().unwrap_or(0),
        adb_ms,
        send_us[send_us.len() / 2]
    );
}

unsafe extern "C" {
    fn CVPixelBufferGetIOSurface(pb: *const CVPixelBuffer) -> *const c_void;
}
