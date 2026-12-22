use super::channels::CHANNEL;
use super::installer::{Installer, Presence, Process, Seen, wait_until_gone};
use super::*;
use agent_screen_model::update::{Agent, QUIT_END_WAIT, QUIT_WAIT};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::time::Instant;

fn agents<const N: usize>(attached: [u64; N]) -> Agents {
    attached.map(Agent::Display).into()
}

/// Held by each test that sets the channel, the agents' displays or the
/// count of installs, which one process has once.
static SHARED: Mutex<()> = Mutex::new(());

/// An update that waits, and a user who pressed Restart Anyway, told that
/// `accepted` end, for whom the feed is being read.
fn reading_the_feed_for(accepted: Agents) -> u64 {
    *CHANNEL.lock() = Some(Channel::Stable);
    set_agents_using(accepted.clone());
    debug_ready("0.0.2".into());
    let turn = next_turn();
    PEEK.set(Some((turn, By::User { agents: accepted })));
    turn
}

/// A feed that offers 0.0.3.
const NEWER: &str = r#"<rss xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle">
<channel><item><sparkle:version>0.0.3</sparkle:version>
<enclosure url="https://example.com/0.0.3.dmg"/></item></channel></rss>"#;

#[test]
fn a_display_opened_while_the_feed_is_read_stops_the_restart() {
    let _shared = SHARED.lock();
    let installs = debug_installs();
    // One more, and one for one: the user agreed to end neither.
    for now in [agents([1, 2]), agents([2])] {
        let turn = reading_the_feed_for(agents([1]));
        set_agents_using(now);
        peeked(turn, Channel::Stable, None);
        assert_eq!(debug_installs(), installs);
        assert_eq!(pending().as_deref(), Some("0.0.2"), "it goes on waiting");
    }

    // Warned of what is open now, the user presses it again.
    let turn = reading_the_feed_for(agents([2]));
    peeked(turn, Channel::Stable, None);
    assert_eq!(debug_installs(), installs + 1);
    assert_eq!(pending(), None);
}

#[test]
fn a_quit_lets_a_read_of_the_feed_start_nothing() {
    let _shared = SHARED.lock();
    let installs = debug_installs();
    let turn = reading_the_feed_for(agents([]));
    let waits = begin_quit(|_| panic!("nothing to wait for"));
    assert!(!waits, "it goes ahead at once");

    // The displays are being dismissed when the feed arrives.
    peeked(turn, Channel::Stable, Some(NEWER));
    assert!(!disarming(), "nothing can call the quit off any more");
    restart(agents([]));
    poll(true);
    install(By::Watch);
    assert!(!set_channel(Channel::Nightly));
    assert_eq!(channel(), Channel::Stable);
    assert_eq!(pending().as_deref(), Some("0.0.2"), "Sparkle installs it");
    assert_eq!(debug_installs(), installs);
    assert!(begin_quit(|_| panic!("the first quit answers")));
}

#[test]
fn a_quit_called_off_leaves_updates_and_later_quits_working() {
    let _shared = SHARED.lock();
    let answers = Rc::new(RefCell::new(Vec::new()));
    let quit = || {
        let answers = answers.clone();
        begin_quit(move |goes| answers.borrow_mut().push(goes))
    };
    let turn = reading_the_feed_for(agents([]));
    refresh(Refresh::disarm);
    assert!(quit(), "it waits for the cancelled installer");
    assert!(quit(), "and so does a second one");
    assert!(answers.borrow().is_empty());
    quit::decide(false);
    assert_eq!(*answers.borrow(), [false], "one answer for the one quit");
    assert!(!quitting());
    assert!(disarming(), "and what was cancelled stays so");
    peeked(turn, Channel::Stable, Some(NEWER));
    assert!(
        pending().is_some(),
        "the read from before counts for nothing"
    );

    // Updates go on.
    refresh(|r| r.cycle_done(false));
    refresh(Refresh::reset);
    let turn = reading_the_feed_for(agents([]));
    peeked(turn, Channel::Stable, Some(NEWER));
    assert_eq!(debug_refresh().1.as_deref(), Some("0.0.3"));

    // And so does the next quit.
    refresh(Refresh::disarm);
    assert!(quit());
    quit::decide(true);
    assert_eq!(*answers.borrow(), [false, true]);
    assert!(quitting() && !disarming());
}

fn error<T>(code: i32) -> io::Result<T> {
    Err(io::Error::from_raw_os_error(code))
}

/// What a process of `name` running `executable` shows this user.
fn seen(name: &str, executable: io::Result<PathBuf>, start: io::Result<u64>) -> Seen {
    Seen {
        start,
        executable,
        name: Ok(name.into()),
        arguments: None,
    }
}

const BUNDLE_ID: &str = "app.agentscreen.test";

/// An `Autoupdate` for `bundle_id` whose program was deleted.
fn deleted(bundle_id: &str) -> Seen {
    let arguments = ["/a/Autoupdate", bundle_id, "/Users/a", "a"];
    Seen {
        arguments: Some(arguments.map(String::from).into()),
        ..seen("Autoupdate", error(libc::ENOENT), Ok(1))
    }
}

const BUNDLE: &str = "/Applications/Agent Screen.app";

/// Where Sparkle's framework has it in the app at `bundle`.
fn autoupdate(bundle: impl AsRef<Path>) -> PathBuf {
    let sparkle = "Contents/Frameworks/Sparkle.framework/Versions/B";
    bundle.as_ref().join(sparkle).join("Autoupdate")
}

fn presence_of(pids: io::Result<Vec<i32>>, see: impl Fn(i32) -> Seen) -> Presence {
    let installer = Installer {
        bundle: BUNDLE.into(),
        bundle_id: BUNDLE_ID.into(),
    };
    installer.presence_among(pids, see)
}

#[test]
fn processes_that_are_not_this_apps_installer_leave_it_absent() {
    let others: Vec<fn() -> Seen> = vec![
        // Root's: macOS keeps their start, and nothing else.
        || seen("launchd", Ok("/sbin/launchd".into()), error(libc::EPERM)),
        || {
            seen(
                "Autoupdate",
                Ok(autoupdate("/Applications/Other.app")),
                error(libc::EPERM),
            )
        },
        // Another copy of Agent Screen, and a name that only starts alike.
        || {
            seen(
                "Autoupdate",
                Ok(autoupdate("/Users/a/Agent Screen.app")),
                Ok(1),
            )
        },
        || {
            seen(
                "Autoupdate",
                Ok(autoupdate("/Applications/Agent Screen.app.old")),
                Ok(1),
            )
        },
        // This app itself.
        || {
            let own = Path::new(BUNDLE).join("Contents/MacOS/AgentScreen");
            seen("AgentScreen", Ok(own), Ok(1))
        },
        // No path, and a name that says enough.
        || seen("helper", error(libc::ENOENT), Ok(1)),
        || deleted("com.example.other"),
        // Exited during the scan, at each step of it.
        || seen("Autoupdate", Ok(autoupdate(BUNDLE)), error(libc::ESRCH)),
        || seen("Autoupdate", error(libc::ESRCH), Ok(1)),
        || Seen {
            start: Ok(1),
            executable: error(libc::EPERM),
            name: error(libc::ESRCH),
            arguments: None,
        },
    ];
    for (at, other) in others.iter().enumerate() {
        assert_eq!(
            presence_of(Ok(vec![7]), |_| other()),
            Presence::Absent,
            "{at}"
        );
    }
    let pids = (0..).take(others.len()).collect();
    let all = presence_of(Ok(pids), |pid| others[usize::try_from(pid).unwrap()]());
    assert_eq!(all, Presence::Absent);
}

#[test]
fn a_process_that_may_be_this_apps_installer_is_not_absent() {
    let launchd = || seen("launchd", Ok("/sbin/launchd".into()), error(libc::EPERM));
    let ours = || seen("Autoupdate", Ok(autoupdate(BUNDLE)), Ok(5));
    let unclear: [fn() -> Seen; 5] = [
        // One that runs as root.
        || seen("Autoupdate", Ok(autoupdate(BUNDLE)), error(libc::EPERM)),
        || seen("Autoupdate", error(libc::EPERM), error(libc::EPERM)),
        || seen("Autoupdate", error(libc::ENOENT), Ok(1)),
        || Seen {
            start: error(libc::EPERM),
            executable: error(libc::EPERM),
            name: error(libc::EPERM),
            arguments: None,
        },
        // Any copy of this app has the bundle id.
        || deleted(BUNDLE_ID),
    ];
    for (at, unclear) in unclear.iter().enumerate() {
        let see = |pid| if pid == 1 { launchd() } else { unclear() };
        assert_eq!(presence_of(Ok(vec![1, 2]), see), Presence::Unknown, "{at}");
        let see = |pid| if pid == 1 { ours() } else { unclear() };
        let running = Presence::Running(vec![Process { pid: 1, start: 5 }]);
        assert_eq!(presence_of(Ok(vec![1, 2]), see), running, "{at}");
    }
    let unlisted = presence_of(error(libc::ENOMEM), |_| unreachable!());
    assert_eq!(unlisted, Presence::Unknown);
}

#[test]
fn a_quit_stays_when_nobody_can_tell_whether_the_installer_runs() {
    let start = Instant::now();
    let looks = Cell::new(0);
    let look = || {
        looks.set(looks.get() + 1);
        Presence::Unknown
    };
    assert!(!wait_until_gone(look, |_| panic!("nothing to end")));
    assert!(start.elapsed() >= QUIT_WAIT + QUIT_END_WAIT);
    assert!(looks.get() > 10, "it keeps looking");

    // One bad look in between doesn't matter.
    let looks = RefCell::new(vec![Presence::Absent, Presence::Unknown]);
    assert!(wait_until_gone(
        || looks.borrow_mut().pop().unwrap(),
        |_| {}
    ));
}

const NIGHTLY: &str = "0.0.3-nightly.20261222.1";

/// A nightly that downloads for a user who has just gone back to Stable.
fn downloading_a_refused_nightly() {
    *CHANNEL.lock() = Some(Channel::Stable);
    FETCH.lock().downloads(NIGHTLY.into());
}

#[test]
fn a_quit_waits_for_a_download_the_channel_refuses() {
    let _shared = SHARED.lock();
    let answers = Rc::new(RefCell::new(Vec::new()));
    let quit = || {
        let answers = answers.clone();
        begin_quit(move |goes| answers.borrow_mut().push(goes))
    };
    downloading_a_refused_nightly();
    assert!(quit(), "no installer runs, but one may start");
    assert!(disarming(), "what it stages is cancelled");
    assert!(
        answers.borrow().is_empty(),
        "so no display is dismissed yet"
    );

    // It doesn't end, and no installer shows.
    let start = Instant::now();
    assert!(!quit::settled(
        || Presence::Absent,
        |_| panic!("nothing to end")
    ));
    assert!(start.elapsed() >= QUIT_WAIT + QUIT_END_WAIT);
    quit::decide(false);
    assert_eq!(*answers.borrow(), [false]);
    assert!(!quitting() && disarming());

    // Once Sparkle's session is over the next quit goes.
    assert!(quit());
    FETCH.lock().session_over();
    assert!(quit::settled(
        || Presence::Absent,
        |_| panic!("nothing to end")
    ));
    quit::decide(true);
    assert_eq!(*answers.borrow(), [false, true]);
    assert!(
        !refresh(|r| r.may_check()),
        "and Sparkle starts nothing more"
    );
}

#[test]
fn an_installer_that_starts_late_and_cannot_be_ended_calls_the_quit_off() {
    let _shared = SHARED.lock();
    let late = Presence::Running(vec![Process { pid: 7, start: 5 }]);
    // One this user can't end, and one nobody can tell from others.
    for (shows, ends) in [(late, true), (Presence::Unknown, false)] {
        downloading_a_refused_nightly();
        let answers = Rc::new(RefCell::new(Vec::new()));
        let told = answers.clone();
        assert!(begin_quit(move |goes| told.borrow_mut().push(goes)));

        // The download is done, and its installer shows up a second later.
        FETCH.lock().launches(NIGHTLY.into(), fetch::now());
        FETCH.lock().session_over();
        let start = Instant::now();
        let ended = Cell::new(0);
        let look = || {
            if start.elapsed() < Duration::from_secs(1) {
                Presence::Absent
            } else {
                shows.clone()
            }
        };
        let goes = quit::settled(look, |_| ended.set(ended.get() + 1));
        assert!(!goes, "{shows:?}");
        assert_eq!(ended.get() > 0, ends, "{shows:?}");
        quit::decide(goes);
        assert_eq!(*answers.borrow(), [false], "before any display goes");
        assert!(!quitting() && disarming());
        FETCH.lock().launched(fetch::now());
    }
}

#[test]
fn a_quit_leaves_a_download_the_channel_takes() {
    let _shared = SHARED.lock();
    *CHANNEL.lock() = Some(Channel::Stable);
    FETCH.lock().downloads("0.0.3".into());
    assert!(!begin_quit(|_| panic!("nothing to wait for")));
    assert!(!disarming());
    FETCH.lock().session_over();
}

const PLAYS_INSTALLER: &str = "AGENTSCREEN_TEST_PLAYS_INSTALLER";

/// What `frozen_installer` runs. Nothing in a test run of its own.
#[test]
fn plays_an_installer() {
    if std::env::var_os(PLAYS_INSTALLER).is_some() {
        std::thread::sleep(Duration::from_secs(60));
    }
}

/// A child that ends with the test, passed or not.
struct Ended(std::process::Child);

impl Drop for Ended {
    fn drop(&mut self) {
        self.0.kill().ok();
        self.0.wait().ok();
    }
}

/// A process that looks like Sparkle's installer in the app at `bundle` and
/// is frozen, so that it takes no message and no SIGTERM. macOS ends a copy
/// of a program of its own, so this copies the test's.
fn frozen_installer(bundle: &Path) -> Ended {
    let program = autoupdate(bundle);
    fs_err::create_dir_all(program.parent().unwrap()).unwrap();
    fs_err::copy(std::env::current_exe().unwrap(), &program).unwrap();
    let child = Command::new(program)
        .args([BUNDLE_ID, "plays_an_installer"])
        .env(PLAYS_INSTALLER, "1")
        .stdout(std::process::Stdio::null())
        .spawn()
        .map(Ended)
        .unwrap();
    // SAFETY: `kill` touches no memory, and the pid is this test's child.
    let frozen = unsafe { libc::kill(child.0.id().cast_signed(), libc::SIGSTOP) };
    assert_eq!(frozen, 0);
    child
}

#[test]
fn a_quit_ends_an_installer_that_does_not_respond_and_no_other_one() {
    let dir = tempfile::tempdir().unwrap();
    let dir = fs_err::canonicalize(dir.path()).unwrap();
    // Two copies of one app, so their installers get the same bundle id.
    let (bundle, copy) = (dir.join("Agent Screen.app"), dir.join("Copy.app"));
    let installer = Installer {
        bundle: bundle.clone(),
        bundle_id: BUNDLE_ID.into(),
    };
    let mut other = frozen_installer(&copy);
    assert_eq!(installer.presence(), Presence::Absent, "on a whole Mac");
    let mut child = frozen_installer(&bundle);
    let Presence::Running(running) = installer.presence() else {
        panic!("{:?}", installer.presence());
    };
    let [process] = running[..] else {
        panic!("{running:?}");
    };
    assert_eq!(process.pid, child.0.id().cast_signed());

    // A pid that another process has by now, and another copy's installer.
    installer.end(&[Process {
        start: process.start - 1,
        ..process
    }]);
    let others = Installer {
        bundle: copy,
        bundle_id: BUNDLE_ID.into(),
    };
    let Presence::Running(running) = others.presence() else {
        panic!("{:?}", others.presence());
    };
    installer.end(&running);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(child.0.try_wait().unwrap(), None);
    assert_eq!(other.0.try_wait().unwrap(), None);

    let start = Instant::now();
    let gone = wait_until_gone(
        || installer.presence(),
        |processes| installer.end(processes),
    );
    assert!(gone);
    assert!(start.elapsed() >= QUIT_WAIT, "it gets time to exit itself");
    assert!(!child.0.wait().unwrap().success());
    assert_eq!(other.0.try_wait().unwrap(), None, "another copy's stays");
    drop(other);
    assert_eq!(others.presence(), Presence::Absent);
}
