use super::*;
use crate::linux::input::InputOrigin;
use crate::linux::sway_ipc::encode_frame;
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

/// Ask the Sway at `sock`, give up after `patience`, and cancel after
/// `cancel_after`: why it failed, and how long that took.
fn ask(sock: &Path, patience: Duration, cancel_after: Option<Duration>) -> (String, Duration) {
    let (task, paused) = (AtomicBool::new(false), AtomicBool::new(false));
    let generation = AtomicU64::new(0);
    let cancel = TaskCancel {
        task: &task,
        paused: &paused,
        generation: &generation,
        expected_gen: 0,
        origin: InputOrigin::Agent,
    };
    std::thread::scope(|scope| {
        if let Some(after) = cancel_after {
            let task = &task;
            scope.spawn(move || {
                std::thread::sleep(after);
                task.store(true, Ordering::Release);
            });
        }
        let began = Instant::now();
        let why = read_windows_until(sock, began + patience, &cancel).unwrap_err();
        (why.to_string(), began.elapsed())
    })
}

#[track_caller]
fn ends_in_time(sock: &Path) {
    let (why, took) = ask(sock, Duration::from_millis(200), None);
    assert!(why.contains("in time"), "{why}");
    assert!(took >= Duration::from_millis(200), "{took:?}");
    assert!(took < Duration::from_secs(1), "{took:?}");

    let soon = Some(Duration::from_millis(100));
    let (why, took) = ask(sock, Duration::from_secs(20), soon);
    assert!(why.contains("cancelled"), "{why}");
    assert!(took < Duration::from_secs(1), "{took:?}");
}

#[test]
fn a_sway_that_takes_no_more_callers_holds_nobody_up() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("sway.sock");
    let server = Socket::new(Domain::UNIX, Type::STREAM, None).unwrap();
    server.bind(&SockAddr::unix(&sock).unwrap()).unwrap();
    server.listen(0).unwrap();
    let _first = UnixStream::connect(&sock).unwrap();
    ends_in_time(&sock);
}

#[test]
fn a_sway_that_never_answers_holds_nobody_up() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("sway.sock");
    let _server = UnixListener::bind(&sock).unwrap();
    ends_in_time(&sock);
}

#[test]
fn a_sway_that_answers_byte_by_byte_holds_nobody_up() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("sway.sock");
    let server = UnixListener::bind(&sock).unwrap();
    std::thread::spawn(move || {
        let answer = encode_frame(MSG_GET_TREE, &[b' '; 4000]).unwrap();
        for caller in server.incoming() {
            let mut caller = caller.unwrap();
            for byte in &answer {
                if caller.write_all(&[*byte]).is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    });
    ends_in_time(&sock);
}
