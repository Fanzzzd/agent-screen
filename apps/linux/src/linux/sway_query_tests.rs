use super::*;
use crate::linux::input::InputOrigin;
use crate::linux::sway_ipc::encode_frame;
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

/// Run `what` as an agent's command that is cancelled after `cancel_after`.
fn as_command<T>(cancel_after: Option<Duration>, what: impl FnOnce(&TaskCancel<'_>) -> T) -> T {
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
        what(&cancel)
    })
}

/// Ask the Sway at `sock`, give up after `patience`, and cancel after
/// `cancel_after`: why it failed, and how long that took.
fn ask(sock: &Path, patience: Duration, cancel_after: Option<Duration>) -> (String, Duration) {
    as_command(cancel_after, |cancel| {
        let began = Instant::now();
        let why = read_windows_until(sock, began + patience, cancel).unwrap_err();
        (why.to_string(), began.elapsed())
    })
}

/// Connect to `address` over TCP, where a connection is made in the background.
fn connect(
    address: SocketAddr,
    patience: Duration,
    cancel_after: Option<Duration>,
) -> io::Result<()> {
    as_command(cancel_after, |cancel| {
        let sway = Bounded {
            socket: Socket::new(Domain::IPV4, Type::STREAM, None)?,
            deadline: Instant::now() + patience,
            cancel,
        };
        sway.connect(&address.into())?;
        sway.socket.peer_addr().map(drop)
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
    let sway = std::thread::spawn(move || {
        let answer = encode_frame(MSG_GET_TREE, &[b' '; 4000]).unwrap();
        // `ends_in_time` asks twice.
        for caller in server.incoming().take(2) {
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
    sway.join().unwrap();
}

#[test]
fn a_connection_made_in_the_background_is_waited_for() {
    let patience = Duration::from_secs(20);
    let server = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let address = server.local_addr().unwrap();
    connect(address, patience, None).unwrap();
    drop(server);
    let why = connect(address, patience, None).unwrap_err();
    assert_eq!(why.kind(), ErrorKind::ConnectionRefused, "{why}");
}

#[test]
fn a_connection_never_made_holds_nobody_up() {
    let server = Socket::new(Domain::IPV4, Type::STREAM, None).unwrap();
    let any = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
    server.bind(&any.into()).unwrap();
    server.listen(0).unwrap();
    let address = server.local_addr().unwrap().as_socket().unwrap();
    let _first = TcpStream::connect(address).unwrap();

    let began = Instant::now();
    let why = connect(address, Duration::from_millis(200), None).unwrap_err();
    assert_eq!(why.kind(), ErrorKind::TimedOut, "{why}");
    let soon = Some(Duration::from_millis(100));
    let why = connect(address, Duration::from_secs(20), soon).unwrap_err();
    assert!(why.to_string().contains("cancelled"), "{why}");
    assert!(began.elapsed() < Duration::from_secs(2));
}
