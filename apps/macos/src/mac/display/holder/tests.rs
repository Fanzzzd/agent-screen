use super::server::{Displays, hold};
use super::*;
use std::io::{Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread::JoinHandle;

/// How many of `Fake`'s displays with one serial are up: each test has its
/// own serial.
static UP: [AtomicU32; 5] = [const { AtomicU32::new(0) }; 5];

struct Fake(usize);

impl Displays for Fake {
    fn make(spec: &Spec) -> Option<(u32, Self)> {
        let test = spec.serial as usize;
        let made = UP[test].fetch_add(1, Ordering::SeqCst);
        Some((made + 40, Self(test)))
    }
    fn set_mode(&self, mode: Mode) -> bool {
        mode.width < 5_000
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        UP[self.0].fetch_sub(1, Ordering::SeqCst);
    }
}

fn up(test: usize) -> u32 {
    UP[test].load(Ordering::SeqCst)
}

fn mode(width: u32) -> Mode {
    Mode {
        width,
        height: 800,
        hz: 60.0,
        hidpi: true,
    }
}

fn spec(test: usize) -> Spec {
    Spec {
        name: "Agent Screen 1".into(),
        max_pixels: (5120, 3200),
        millimeters: (295.6, 184.7),
        vendor: 1,
        product: 2,
        serial: u32::try_from(test).unwrap(),
        mode: mode(1280),
    }
}

fn holder() -> (Lines, JoinHandle<()>) {
    let (ours, theirs) = UnixStream::pair().unwrap();
    (
        Lines::new(ours),
        std::thread::spawn(|| hold::<Fake>(theirs)),
    )
}

fn ask(lines: &mut Lines, ask: &Ask) -> Answer {
    lines.send(ask).unwrap();
    lines.receive().unwrap()
}

fn keep(lines: &mut Lines, path: &std::path::Path, secs: u64, ends: &[OwnedFd]) {
    let ask = Ask::Keep {
        path: path.into(),
        secs,
        note: "the note".into(),
        fds: ends.len(),
    };
    assert_eq!(tests::ask(lines, &ask), Answer::Done(true));
    let ends: Vec<_> = ends.iter().map(AsFd::as_fd).collect();
    fds::send(lines.stream(), &ends).unwrap();
    assert_eq!(lines.receive::<Answer>().unwrap(), Answer::Done(true));
}

#[test]
fn displays_come_change_and_go_as_asked_and_the_rest_go_with_the_app() {
    let (mut app, holder) = holder();
    assert_eq!(ask(&mut app, &Ask::Make(spec(0))), Answer::Made(Some(40)));
    assert_eq!(ask(&mut app, &Ask::Make(spec(0))), Answer::Made(Some(41)));
    let resize = |id, width| Ask::SetMode {
        id,
        mode: mode(width),
    };
    assert_eq!(ask(&mut app, &resize(40, 1920)), Answer::Done(true));
    assert_eq!(ask(&mut app, &resize(40, 5_000)), Answer::Done(false));
    assert_eq!(ask(&mut app, &resize(42, 1920)), Answer::Done(false));
    assert_eq!(ask(&mut app, &Ask::Release { id: 40 }), Answer::Done(true));
    assert_eq!(ask(&mut app, &Ask::Release { id: 40 }), Answer::Done(false));
    assert_eq!(up(0), 1);
    drop(app);
    holder.join().unwrap();
    assert_eq!(up(0), 0);
}

#[test]
fn the_next_run_gets_the_displays_the_note_and_the_open_pipes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("displays.sock");
    let (mut app, holder) = holder();
    ask(&mut app, &Ask::Make(spec(1)));
    let (mut read, write) = std::io::pipe().unwrap();
    keep(&mut app, &path, 20, &[write.into()]);
    drop(app);

    let mut next = Lines::new(UnixStream::connect(&path).unwrap());
    let hello: Hello = next.receive().unwrap();
    assert_eq!(
        (hello.protocol, hello.displays, hello.note.as_str()),
        (PROTOCOL, vec![40], "the note")
    );
    next.send(&Ask::Take).unwrap();
    let mut ends = fds::receive(next.stream(), hello.fds).unwrap();
    let mut pipe = std::fs::File::from(ends.remove(0));
    pipe.write_all(b"still open").unwrap();
    drop(pipe);
    // The holder still serves, and has let go of the pipe or not: only the
    // text matters here.
    let mut text = [0; 10];
    read.read_exact(&mut text).unwrap();
    assert_eq!(&text, b"still open");
    assert!(!path.exists());
    assert_eq!(ask(&mut next, &Ask::Release { id: 40 }), Answer::Done(true));
    drop(next);
    holder.join().unwrap();
}

#[test]
fn kept_displays_go_when_no_next_run_comes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("displays.sock");
    let (mut app, holder) = holder();
    ask(&mut app, &Ask::Make(spec(2)));
    keep(&mut app, &path, 0, &[]);
    holder.join().unwrap();
    assert_eq!(up(2), 0);
    assert!(!path.exists());
}

#[test]
fn kept_displays_go_when_the_next_run_cannot_use_them() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("displays.sock");
    let (mut app, holder) = holder();
    ask(&mut app, &Ask::Make(spec(3)));
    keep(&mut app, &path, 20, &[]);
    drop(UnixStream::connect(&path).unwrap());
    holder.join().unwrap();
    assert_eq!(up(3), 0);
}

#[test]
fn kept_displays_go_when_the_next_run_connects_and_never_takes_them() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("displays.sock");
    let (mut app, holder) = holder();
    ask(&mut app, &Ask::Make(spec(4)));
    keep(&mut app, &path, 1, &[]);
    let _stuck = UnixStream::connect(&path).unwrap();
    holder.join().unwrap();
    assert_eq!(up(4), 0);
}
