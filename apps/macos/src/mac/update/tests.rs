use super::channels::CHANNEL;
use super::installer::{Installer, Presence, Process, Seen, wait_until_gone};
use super::job::Job;
use super::quit::{Begun, begin, decide, settled};
use super::user_driver::{CHOICE_DISMISS, CHOICE_INSTALL, CHOICE_SKIP, answer_offer, ask};
use super::*;
use agent_screen_model::update::{Agent, Fetch, QUIT_END_WAIT, QUIT_WAIT, Stage};
use objc2_foundation::{NSArray, NSNumber};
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
    decide(false);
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
    decide(true);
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

type Answers = Rc<RefCell<Vec<bool>>>;

/// Begin a quit that tells `answers` whether it goes.
fn quit(answers: &Answers) -> Begun {
    let answers = answers.clone();
    begin(move |goes| answers.borrow_mut().push(goes))
}

/// A user of `channel`, with nothing fetched.
fn on(channel: Channel) {
    *CHANNEL.lock() = Some(channel);
    *FETCH.lock() = Fetch::default();
}

fn absent() -> Presence {
    Presence::Absent
}

fn ends_nothing(_: &[Process]) {
    panic!("nothing to end");
}

fn asks_nothing() -> bool {
    panic!("launchd was asked for nothing");
}

/// The quit that waits is called off, and the next one, with the installer
/// gone, goes. `answers` hears both.
fn called_off_then_goes(answers: &Answers) {
    decide(false);
    assert_eq!(*answers.borrow(), [false], "before any display goes");
    assert!(!quitting() && disarming(), "and it stays cancelled");
    FETCH.lock().session_over();
    assert_eq!(quit(answers), Begun::Settles);
    let goes = settled(absent, ends_nothing, || true);
    assert!(goes);
    decide(goes);
    assert_eq!(*answers.borrow(), [false, true]);
    assert!(!refresh(|r| r.may_check()), "Sparkle starts nothing more");
}

#[test]
fn a_quit_waits_for_a_download_the_channel_refuses() {
    let _shared = SHARED.lock();
    let answers = Answers::default();
    on(Channel::Stable);
    FETCH.lock().downloads(NIGHTLY.into());
    assert_eq!(quit(&answers), Begun::Settles, "an installer may yet start");
    assert!(disarming(), "what it stages is cancelled");
    assert!(answers.borrow().is_empty(), "no display is dismissed yet");

    // The download doesn't end, and no installer shows.
    let start = Instant::now();
    assert!(!settled(absent, ends_nothing, asks_nothing));
    assert!(start.elapsed() >= QUIT_WAIT + QUIT_END_WAIT);
    called_off_then_goes(&answers);
}

#[test]
fn a_quit_waits_until_launchd_has_no_job_for_a_refused_installer() {
    let _shared = SHARED.lock();
    let answers = Answers::default();
    on(Channel::Stable);
    // Sparkle asked for the installer and gave up on it. None has shown.
    let launch = FETCH.lock().launches(NIGHTLY.into());
    FETCH.lock().session_over();
    assert_eq!(quit(&answers), Begun::Settles);
    assert!(
        !settled(absent, ends_nothing, asks_nothing),
        "launchd may not have the job yet"
    );
    FETCH.lock().submitted(launch);
    assert!(!settled(absent, ends_nothing, || false), "it keeps the job");
    decide(false);
    assert_eq!(*answers.borrow(), [false]);

    // The installer starts just before launchd drops the job.
    assert_eq!(quit(&answers), Begun::Settles);
    let running = Cell::new(false);
    let ended = Cell::new(false);
    let goes = settled(
        || {
            if running.get() {
                Presence::Running(vec![Process { pid: 7, start: 5 }])
            } else {
                Presence::Absent
            }
        },
        |_| {
            ended.set(true);
            running.set(false);
        },
        || {
            running.set(true);
            true
        },
    );
    assert!(goes && ended.get(), "it was seen and ended first");
    decide(goes);
    assert_eq!(*answers.borrow(), [false, true]);
}

#[test]
fn an_installer_that_cannot_be_seen_or_ended_calls_the_quit_off() {
    let _shared = SHARED.lock();
    let running = || Presence::Running(vec![Process { pid: 7, start: 5 }]);
    let looks: [(&dyn Fn() -> Presence, bool); 2] =
        [(&running, true), (&|| Presence::Unknown, false)];
    for (look, ends) in looks {
        let answers = Answers::default();
        refresh(Refresh::quit_called_off);
        refresh(Refresh::reset);
        on(Channel::Stable);
        FETCH.lock().downloads(NIGHTLY.into());
        assert_eq!(quit(&answers), Begun::Settles);
        // Nothing is fetched any more, so only the process is in the way.
        FETCH.lock().session_over();
        assert!(!FETCH.lock().may_stage_refused(Channel::Stable));
        let ended = Cell::new(0);
        let goes = settled(look, |_| ended.set(ended.get() + 1), asks_nothing);
        assert!(!goes, "{:?}", look());
        assert_eq!(ended.get() > 0, ends, "{:?}", look());
        called_off_then_goes(&answers);
    }
}

#[test]
fn a_quit_leaves_a_download_the_channel_takes() {
    let _shared = SHARED.lock();
    on(Channel::Stable);
    FETCH.lock().downloads("0.0.3".into());
    assert!(!begin_quit(|_| panic!("nothing to wait for")));
    assert!(!disarming());
    on(Channel::Stable);
}

type Replies = Rc<RefCell<Vec<isize>>>;

/// The Update card offers `version`. The list is what Sparkle hears of the
/// user's answer.
fn offer(version: &str, downloaded: bool) -> Replies {
    let replies = Replies::default();
    let heard = replies.clone();
    let reply = RcBlock::new(move |choice| heard.borrow_mut().push(choice));
    ask(version.into(), downloaded, reply);
    replies
}

#[test]
fn leaving_nightly_withdraws_an_open_offer() {
    let _shared = SHARED.lock();
    for downloaded in [false, true] {
        on(Channel::Nightly);
        let replies = offer(NIGHTLY, downloaded);
        *CHANNEL.lock() = Some(Channel::Stable);
        channels::leave_nightly();
        assert_eq!(*replies.borrow(), [CHOICE_SKIP], "without a press");
        answer_offer(CHOICE_INSTALL);
        assert_eq!(*replies.borrow(), [CHOICE_SKIP], "too late");
        assert!(!FETCH.lock().downloads_refused(Channel::Stable));
    }
    // One of this channel's stays open.
    let replies = offer("0.0.3", false);
    channels::leave_nightly();
    assert!(replies.borrow().is_empty());
    refresh(Refresh::reset);
    answer_offer(CHOICE_INSTALL);
    assert_eq!(*replies.borrow(), [CHOICE_INSTALL]);
    on(Channel::Stable);
}

#[test]
fn an_offer_the_channel_refuses_by_now_starts_nothing() {
    let _shared = SHARED.lock();
    for choice in [CHOICE_INSTALL, CHOICE_DISMISS] {
        on(Channel::Nightly);
        let replies = offer(NIGHTLY, false);
        *CHANNEL.lock() = Some(Channel::Stable);
        answer_offer(choice);
        assert_eq!(*replies.borrow(), [CHOICE_SKIP]);
        assert!(disarming() && !FETCH.lock().downloads_refused(Channel::Stable));
    }
}

#[test]
fn a_quit_that_settles_takes_no_install() {
    let _shared = SHARED.lock();
    // Another version is being cancelled, which `settled` saw the end of.
    on(Channel::Stable);
    refresh(Refresh::disarm);
    let answers = Answers::default();
    assert_eq!(quit(&answers), Begun::Settles);
    refresh(|r| r.cycle_done(false));
    refresh(|r| r.feed_loaded(false));
    assert!(settled(absent, ends_nothing, asks_nothing));
    let replies = offer("0.0.3", false);
    answer_offer(CHOICE_INSTALL);
    assert!(!replies.borrow().contains(&CHOICE_INSTALL));

    // Nor does an offer of a refused version survive the start of one.
    decide(false);
    refresh(Refresh::reset);
    on(Channel::Nightly);
    let replies = offer(NIGHTLY, false);
    *CHANNEL.lock() = Some(Channel::Stable);
    assert_eq!(quit(&answers), Begun::Settles);
    assert_eq!(*replies.borrow(), [CHOICE_SKIP]);
    answer_offer(CHOICE_INSTALL);
    assert_eq!(*replies.borrow(), [CHOICE_SKIP]);
}

#[test]
fn a_quit_right_after_an_install_was_agreed_to_waits_for_its_download() {
    let _shared = SHARED.lock();
    on(Channel::Nightly);
    let replies = offer(NIGHTLY, false);
    answer_offer(CHOICE_INSTALL);
    assert_eq!(*replies.borrow(), [CHOICE_INSTALL]);
    // Sparkle's block that starts the download hasn't run yet.
    *CHANNEL.lock() = Some(Channel::Stable);
    let answers = Answers::default();
    assert_eq!(quit(&answers), Begun::Settles);
    assert!(!settled(absent, ends_nothing, asks_nothing));
    called_off_then_goes(&answers);
}

#[test]
fn a_quit_finds_the_refused_installer_that_a_failed_one_did_not_replace() {
    let _shared = SHARED.lock();
    let answers = Answers::default();
    on(Channel::Stable);
    let nightly = FETCH.lock().launches(NIGHTLY.into());
    FETCH.lock().submitted(nightly);
    let release = FETCH.lock().launches("0.0.2".into());
    FETCH.lock().submitted(release);
    FETCH.lock().session_over();
    assert_eq!(quit(&answers), Begun::Settles);
    assert!(!settled(absent, ends_nothing, || false));
    called_off_then_goes(&answers);
}

/// Ends launchd's test job, passed or not.
struct EndsJob(String);

impl Drop for EndsJob {
    fn drop(&mut self) {
        Command::new("/bin/launchctl")
            .args(["remove", &self.0])
            .status()
            .ok();
    }
}

/// The installers of an app and of its copy, with the same label, each
/// program a file that can't run.
fn app_and_copy(dir: &Path, bundle_id: &str) -> [Installer; 2] {
    let dir = fs_err::canonicalize(dir).unwrap();
    ["Agent Screen.app", "Copy.app"].map(|app| {
        let bundle = dir.join(app);
        let program = autoupdate(&bundle);
        fs_err::create_dir_all(program.parent().unwrap()).unwrap();
        fs_err::write(program, "").unwrap();
        Installer {
            bundle,
            bundle_id: bundle_id.into(),
        }
    })
}

/// A job as launchd lists it, with these `ProgramArguments`.
fn job(label: &str, arguments: Option<&AnyObject>) -> Retained<NSArray<Job>> {
    let label = NSString::from_str(label);
    let mut keys = vec![NSString::from_str("Label")];
    let mut values: Vec<&AnyObject> = vec![&label];
    if let Some(arguments) = arguments {
        keys.push(NSString::from_str("ProgramArguments"));
        values.push(arguments);
    }
    let keys: Vec<&NSString> = keys.iter().map(|key| &**key).collect();
    NSArray::from_retained_slice(&[NSDictionary::from_slices(&keys, &values)])
}

#[test]
fn a_job_that_does_not_say_what_it_runs_may_be_this_apps() {
    let dir = tempfile::tempdir().unwrap();
    let [ours, copy] = app_and_copy(dir.path(), BUNDLE_ID);
    let label = ours.job_label();
    let runs = |program: &Path| {
        NSArray::from_retained_slice(&[NSString::from_str(&program.to_string_lossy())])
    };
    assert!(ours.may_have_one_of(&job(&label, None)), "no arguments");
    let text = NSString::from_str("/a/Autoupdate");
    assert!(ours.may_have_one_of(&job(&label, Some(&text))), "no list");
    let empty = NSArray::<NSString>::new();
    assert!(ours.may_have_one_of(&job(&label, Some(&empty))), "empty");
    let numbers = NSArray::from_retained_slice(&[NSNumber::new_i32(1)]);
    assert!(
        ours.may_have_one_of(&job(&label, Some(&numbers))),
        "no text"
    );
    // A file that is gone, names that depend on the folder launchd is in,
    // though these exist from here, and folders.
    assert!(Path::new("Cargo.toml").is_file());
    let unclear = [
        "/nonexistent/Autoupdate",
        "",
        ".",
        "..",
        "Cargo.toml",
        "/",
        "/usr/bin",
    ];
    for program in unclear {
        let job = job(&label, Some(&runs(Path::new(program))));
        assert!(ours.may_have_one_of(&job), "{program:?}");
    }
    let other = job(&label, Some(&runs(Path::new("/usr/bin/true"))));
    assert!(!ours.may_have_one_of(&other), "a file outside this app");

    let own = runs(&autoupdate(&ours.bundle));
    assert!(ours.may_have_one_of(&job(&label, Some(&own))));
    assert!(!copy.may_have_one_of(&job(&label, Some(&own))), "not its");
    assert!(!ours.may_have_one_of(&job("app.other-sparkle-updater", None)));
}

#[test]
fn a_look_at_launchds_jobs_removes_none() {
    let dir = tempfile::tempdir().unwrap();
    let id = format!("{BUNDLE_ID}.job{}", std::process::id());
    let [ours, copy] = app_and_copy(dir.path(), &id);
    assert!(ours.job_is_gone(), "launchd has no such job");

    // launchd tries this one again and again, so it stays.
    let job = EndsJob(ours.job_label());
    let launchctl = |arguments: &[&str]| {
        let done = Command::new("/bin/launchctl").args(arguments).output();
        done.unwrap().status.success()
    };
    let submit = |installer: &Installer| {
        let program = autoupdate(&installer.bundle);
        launchctl(&["submit", "-l", &job.0, "--", &program.to_string_lossy()])
    };
    assert!(submit(&ours));
    assert_eq!(ours.presence(), Presence::Absent, "no process shows");
    assert!(!ours.job_is_gone() && copy.job_is_gone());
    assert!(!ours.job_is_gone(), "it isn't removed");
    assert!(launchctl(&["list", &job.0]));

    // The copy's takes its place, as Sparkle replaces one, between two looks.
    assert!(launchctl(&["remove", &job.0]));
    let start = Instant::now();
    while !submit(&copy) || copy.job_is_gone() {
        assert!(start.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(ours.job_is_gone());
    assert!(!copy.job_is_gone(), "the copy's is still there");
    assert!(launchctl(&["list", &job.0]));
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

/// The user's Check for Updates…, up to the update the card offers.
fn follows(version: &str) {
    *CHANNEL.lock() = Some(Channel::Stable);
    refresh(Refresh::reset);
    PENDING.set(None);
    FETCH.lock().session_over();
    follow::change(|follow| *follow = Follow::default());
    follow::change(Follow::asks);
    offer(version, false);
}

fn stage() -> Option<&'static str> {
    follow::shown().map(|followed| followed.stage.as_str())
}

#[test]
fn update_on_the_card_shows_the_download_until_it_is_ready() {
    let _shared = SHARED.lock();
    follows("0.0.2");
    assert_eq!(stage(), Some("available"));
    follow::accept();
    assert_eq!(stage(), Some("downloading"), "before Sparkle's first word");
    debug_ready("0.0.2".into());
    assert_eq!(stage(), None, "the ready card takes over");
    assert_eq!(pending().as_deref(), Some("0.0.2"), "the watch installs it");
    PENDING.set(None);
}

#[test]
fn a_session_that_ends_leaves_a_check_that_waits_for_it() {
    let _shared = SHARED.lock();
    follows("0.0.2");
    follow::close();
    assert_eq!(stage(), None);
    follow::change(Follow::asks);
    follow::wait_for_tests();
    follow::session_over(false);
    assert_eq!(stage(), Some("checking"), "the user's check is next");
    follow::cancel();
    follow::check_once_free();
    follow::change(Follow::asks);
    follow::session_over(false);
    assert_eq!(stage(), None);
    follow::change(Follow::asks);
    follow::session_over(true);
    assert_eq!(stage(), Some("failed"), "a stuck installer gets an answer");
    follow::close();
}

#[test]
fn a_restart_that_agents_hold_up_takes_its_card_back() {
    let _shared = SHARED.lock();
    let turn = reading_the_feed_for(agents([1]));
    follow::change(|follow| follow.restarts("0.0.2".into()));
    set_agents_using(agents([1, 2]));
    peeked(turn, Channel::Stable, None);
    assert_eq!(stage(), None, "the ready card warns");
    PENDING.set(None);
    set_agents_using(agents([]));
}

#[test]
fn a_made_up_update_leaves_a_real_offer_alone() {
    let _shared = SHARED.lock();
    follows("0.0.2");
    let replies = offer("0.0.2", false);
    // SAFETY: `+new` of NSObject takes no arguments. Nothing messages it here.
    let sparkle: Retained<AnyObject> = unsafe { msg_send![objc2::class!(NSObject), new] };
    UPDATER.set(Some(sparkle));
    debug_ready("0.2.0".into());
    follow::preview(Stage::Checking);
    UPDATER.set(None);
    assert_eq!(pending(), None);
    assert_eq!(stage(), Some("available"), "the card still asks");
    follow::close();
    assert_eq!(*replies.borrow(), [CHOICE_DISMISS], "and Sparkle hears");
}
