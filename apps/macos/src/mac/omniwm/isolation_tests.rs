//! One unsettled window must not hold up displays, and startup must not spend
//! the acknowledgement budget. `FakeOmniWM` applies the whole claims directory
//! as `OmniWM` does: one slow pass at a time, dropped when a newer file lands.

use super::*;
use crate::mac::omniwm::fs::read_ack;
use std::collections::{BTreeMap, HashMap};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Unsettled {
    /// `OmniWM` writes no acknowledgement for the producer, and looks at the
    /// window again only as it reads a new file.
    Silent,
    /// `OmniWM` acknowledges the generation and skips the window for now.
    Reported,
    /// `OmniWM` acknowledges the generation and refuses the window.
    Refused,
    /// The app closed the window and opened it again under the same number.
    /// `OmniWM` gives up its hold as it reads the first file that names it, in
    /// the order of their ids, and refuses the window in each file until that
    /// file has left it out.
    Reopened,
}

struct FakeOmniWM {
    stop: Arc<AtomicBool>,
    settled: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl FakeOmniWM {
    /// Every pass takes `apply`. Window `id` stays unsettled until [`Self::settle`].
    fn start(root: &Path, apply: Duration, unsettled: Option<(u32, Unsettled)>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let settled = Arc::new(AtomicBool::new(false));
        let (stopping, settling) = (Arc::clone(&stop), Arc::clone(&settled));
        let root = root.to_path_buf();
        let thread = std::thread::spawn(move || {
            // OmniWM does no work while no producer has a file.
            let watches = |hold| matches!(hold, Some((_, how)) if how != Unsettled::Silent);
            let mut applied = Some((BTreeMap::new(), watches(unsettled)));
            let mut retired: Option<BTreeSet<String>> = None;
            while !stopping.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(5));
                let hold = unsettled.filter(|_| !settling.load(Ordering::Acquire));
                let pass = (documents(&root), watches(hold));
                if applied.as_ref() == Some(&pass) {
                    continue;
                }
                std::thread::sleep(apply);
                if documents(&root) != pass.0 {
                    continue;
                }
                let naming = |window| {
                    let names = move |document: &ClaimDocument| {
                        document.windows.iter().any(|claim| claim.id == window)
                    };
                    let ids = pass.0.iter().filter(move |(_, d)| names(d));
                    ids.map(|(id, _)| id.clone()).collect::<BTreeSet<_>>()
                };
                let mut gives_up = None;
                if let Some((window, Unsettled::Reopened)) = hold {
                    let naming = naming(window);
                    if let Some(retired) = &mut retired {
                        retired.retain(|id| naming.contains(id));
                    } else if !naming.is_empty() {
                        gives_up = naming.first().cloned();
                        retired = Some(naming);
                    }
                }
                for (id, document) in &pass.0 {
                    let hold = match hold {
                        Some((window, Unsettled::Reopened)) => {
                            let refused = retired.as_ref().is_some_and(|ids| ids.contains(id));
                            let silent = gives_up.as_ref() == Some(id);
                            refused.then_some(if silent {
                                (window, Unsettled::Silent)
                            } else {
                                (window, Unsettled::Refused)
                            })
                        }
                        hold => hold,
                    };
                    acknowledge(&root, id, document, hold);
                }
                applied = Some(pass);
            }
        });
        Self {
            stop,
            settled,
            thread: Some(thread),
        }
    }

    fn settle(&self) {
        self.settled.store(true, Ordering::Release);
    }
}

impl Drop for FakeOmniWM {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            thread.join().unwrap();
        }
    }
}

fn documents(root: &Path) -> BTreeMap<String, ClaimDocument> {
    fs_err::read_dir(root.join("v1/claims"))
        .unwrap()
        .flatten()
        .filter(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
        .filter_map(|entry| serde_json::from_slice(&fs_err::read(entry.path()).ok()?).ok())
        .map(|document: ClaimDocument| (document.producer.id.clone(), document))
        .collect()
}

fn acknowledge(root: &Path, id: &str, document: &ClaimDocument, hold: Option<(u32, Unsettled)>) {
    let held =
        hold.and_then(|(id, how)| Some((document.windows.iter().find(|w| w.id == id)?, how)));
    let skipped = match held {
        Some((_, Unsettled::Silent)) => return,
        Some((window, how)) => vec![SkippedResource {
            kind: "window".into(),
            id: Some(window.id),
            owner_pid: Some(window.owner_pid),
            token: None,
            reason: match how {
                Unsettled::Reported => "windowNotSettled",
                _ => "windowNotPresent",
            }
            .into(),
        }],
        None => Vec::new(),
    };
    write_ack(root, id, document, skipped);
}

fn publisher(root: &Path) -> Arc<Publisher> {
    Arc::new(Publisher::with_running(
        root.to_path_buf(),
        Arc::new(|| vec![None]),
    ))
}

/// Display 5 with window 7 of process 99 on it.
fn claims() -> Claims {
    let mut claims = Claims::new();
    claims.add_display(5);
    claims.claim(7, 5);
    claims
}

fn sync(publisher: &Publisher, claims: &Claims) {
    sync_from_claims_with(
        publisher,
        claims,
        || Some(HashMap::from([(7, 99), (8, 99)])),
        |_| None,
    )
    .unwrap();
}

fn soon() -> crate::mac::claims::ConfirmDeadline {
    crate::mac::claims::confirm_before(Instant::now() + Duration::from_millis(400))
}

#[test]
fn an_unacknowledged_window_does_not_block_a_display() {
    let temp = root();
    let publisher = publisher(temp.path());
    let mut claims = claims();
    let _omniwm = FakeOmniWM::start(temp.path(), Duration::ZERO, Some((7, Unsettled::Silent)));
    sync(&publisher, &claims);

    let _deadline = soon();
    let reservation = publisher.reserve_display("Agent Screen 2", 33).unwrap();
    claims.add_display(6);
    sync(&publisher, &claims);
    reservation.unwrap().confirm(6).unwrap();

    let error = publisher.wait_window(7, || {}).unwrap_err();
    assert!(error.contains("did not apply the claim for window 7"));
}

#[test]
fn an_owner_reservation_shares_a_file_with_the_windows_that_replace_it() {
    let temp = root();
    let publisher = publisher(temp.path());
    let _omniwm = FakeOmniWM::start(temp.path(), Duration::ZERO, None);
    sync(&publisher, &claims());
    let _owner = publisher.reserve_window_owner(99).unwrap().unwrap();

    let documents = documents(temp.path());
    let owners: Vec<_> = documents
        .values()
        .filter(|document| !document.window_owner_reservations.is_empty())
        .collect();
    assert_eq!(owners.len(), 1);
    assert_eq!(owners[0].windows, vec![window(7, 99)]);
    assert!(owners[0].displays.is_empty());
    assert_eq!(documents.len(), 3);
}

#[test]
fn the_first_empty_sync_writes_no_file() {
    let temp = root();
    let publisher = publisher(temp.path());
    sync(&publisher, &Claims::new());
    assert!(documents(temp.path()).is_empty());

    // A withdrawal still needs its own empty document.
    sync(&publisher, &claims());
    sync(&publisher, &Claims::new());
    let withdrawn = documents(temp.path());
    assert_eq!(withdrawn.len(), 3);
    for document in withdrawn.values() {
        assert_eq!(document.generation, 2);
        assert!(document.windows.is_empty() && document.displays.is_empty());
    }
}

#[test]
fn a_new_session_with_nothing_claimed_starts_without_a_file() {
    let temp = root();
    let publisher = publisher(temp.path());
    sync(&publisher, &claims());
    fs_err::write(
        temp.path().join("capability.json"),
        r#"{"protocol":"omniwm.external-claims","versions":[1],
            "session":"SESSION-B","claimsDirectory":"v1/claims"}"#,
    )
    .unwrap();
    sync(&publisher, &Claims::new());
    assert!(documents(temp.path()).is_empty());

    sync(&publisher, &claims());
    let documents = documents(temp.path());
    assert_eq!(documents.len(), 3);
    for document in documents.values() {
        assert_eq!(document.session, "SESSION-B");
        assert_eq!(document.generation, 2);
    }
}

#[test]
fn a_slow_first_apply_leaves_time_for_the_reservation() {
    let temp = root();
    let publisher = publisher(temp.path());
    let _omniwm = FakeOmniWM::start(temp.path(), Duration::from_secs(3), None);
    sync(&publisher, &Claims::new());
    std::thread::sleep(Duration::from_millis(100));
    let started = Instant::now();
    let reservation = publisher.reserve_display("Agent Screen 1", 32).unwrap();
    assert!(reservation.is_some());
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn a_window_not_settled_keeps_waiting_until_it_settles() {
    let temp = root();
    let publisher = publisher(temp.path());
    let omniwm = FakeOmniWM::start(temp.path(), Duration::ZERO, Some((7, Unsettled::Reported)));
    let mut claims = claims();
    claims.claim(8, 5);
    sync(&publisher, &claims);
    // Its neighbour in the same acknowledgement is free to move.
    publisher.wait_window(8, || {}).unwrap();

    let waiting = Arc::clone(&publisher);
    let wait = std::thread::spawn(move || waiting.wait_window(7, || {}));
    std::thread::sleep(Duration::from_millis(200));
    assert!(!wait.is_finished());
    omniwm.settle();
    wait.join().unwrap().unwrap();
}

#[test]
fn a_window_that_settles_unseen_is_asked_about_again() {
    let temp = root();
    let publisher = publisher(temp.path());
    let omniwm = FakeOmniWM::start(temp.path(), Duration::ZERO, Some((7, Unsettled::Silent)));
    sync(&publisher, &claims());
    let waiting = Arc::clone(&publisher);
    let wait = std::thread::spawn(move || waiting.wait_window(7, || {}));
    std::thread::sleep(Duration::from_millis(200));
    assert!(!wait.is_finished());
    omniwm.settle();
    wait.join().unwrap().unwrap();
}

#[test]
fn a_window_that_never_settles_times_out_without_permission() {
    let temp = root();
    let publisher = publisher(temp.path());
    let _omniwm = FakeOmniWM::start(temp.path(), Duration::ZERO, Some((7, Unsettled::Reported)));
    sync(&publisher, &claims());
    let _deadline = soon();
    let error = publisher.wait_window(7, || {}).unwrap_err();
    assert!(error.contains("did not apply the claim"), "{error}");
    assert!(error.contains("windowNotSettled"), "{error}");
}

#[test]
fn a_timeout_reports_the_required_and_last_acknowledged_generation() {
    let temp = root();
    let publisher = publisher(temp.path());
    let mut claims = claims();
    {
        let _omniwm = FakeOmniWM::start(temp.path(), Duration::ZERO, None);
        sync(&publisher, &claims);
        publisher.wait_window(7, || {}).unwrap();
    }
    claims.claim(8, 5);
    sync(&publisher, &claims);
    let _deadline = within(Duration::from_millis(150));
    let error = publisher.wait_window(8, || {}).unwrap_err();
    assert!(
        error.ends_with("(required generation 2, last acknowledged 1)"),
        "{error}"
    );
    let error = publisher
        .reserve_display("Agent Screen 2", 33)
        .err()
        .unwrap();
    assert!(error.contains("last acknowledged"), "{error}");
}

#[test]
fn quitting_and_the_dead_process_sweep_remove_every_file() {
    let temp = root();
    let running = publisher(temp.path());
    sync(&running, &claims());
    let own: Vec<_> = documents(temp.path()).into_keys().collect();
    let dead = publisher(temp.path());
    sync(&dead, &claims());
    assert_eq!(documents(temp.path()).len(), 6);

    let swept = sweep_dead_in(temp.path(), &own, |_, _| ProducerLiveness::Dead);
    assert_eq!(swept, 3);
    assert_eq!(documents(temp.path()).into_keys().collect::<Vec<_>>(), own);

    running.withdraw();
    assert!(documents(temp.path()).is_empty());
}

/// The writer holds the publisher's lock and has its file written, short of
/// the rename, when the quit comes.
#[test]
fn a_quit_never_waits_for_a_write_and_no_claim_file_comes_after_it() {
    let temp = root();
    let publisher = Publisher::with_running(temp.path().to_path_buf(), Arc::new(|| vec![None]));
    let directory = temp.path().join("v1/claims");
    let files = || fs_err::read_dir(&directory).unwrap().count();
    {
        let mut client = publisher.state.lock();
        client.desired.windows.push(window(7, 99));
        client
            .desired
            .displays
            .push(DisplayClaim { id: 3, uuid: None });
    }
    publisher.publish(Part::Displays).unwrap();
    publisher.publish(Part::Windows).unwrap();
    assert_eq!(files(), 3);
    publisher.state.lock().desired.windows.push(window(8, 99));
    std::thread::scope(|scope| {
        let mut writer = None;
        publisher.gate.put(
            || {
                writer = Some(scope.spawn(|| publisher.publish(Part::Windows)));
                while files() < 4 {
                    std::thread::yield_now();
                }
                assert!(publisher.state.try_lock().is_none());
                publisher.close(Instant::now() + Duration::from_millis(20));
                assert_eq!(files(), 1, "only the temporary file is left");
            },
            || {},
        );
        assert!(writer.unwrap().join().unwrap().is_err());
    });
    assert_eq!(files(), 0);
    assert_eq!(publisher.publish(Part::Windows), Ok(None));
    assert_eq!(files(), 0);
}

/// Windows 7 and 8, where 7 is a pop-up its app hid while a display held it.
fn beside_a_hidden_popup() -> Claims {
    let mut claims = claims();
    claims.claim(8, 5);
    claims
}

fn within(limit: Duration) -> crate::mac::claims::ConfirmDeadline {
    crate::mac::claims::confirm_before(Instant::now() + limit)
}

#[test]
fn a_window_that_never_settles_blocks_no_other_window_or_launch() {
    let temp = root();
    let publisher = publisher(temp.path());
    let omniwm = FakeOmniWM::start(temp.path(), Duration::ZERO, Some((7, Unsettled::Silent)));
    sync(&publisher, &beside_a_hidden_popup());

    publisher.wait_window(8, || {}).unwrap();
    let owner = publisher.reserve_window_owner(99).unwrap();
    assert!(owner.is_some());

    // The hidden pop-up stays claimed, away from the file the waits look at.
    let holding = |documents: &BTreeMap<String, ClaimDocument>, id| {
        let named = |document: &&ClaimDocument| document.windows.contains(&window(id, 99));
        documents.values().filter(named).count()
    };
    let before = documents(temp.path());
    assert_eq!(before.len(), 3);
    assert_eq!((holding(&before, 7), holding(&before, 8)), (1, 2));
    let held = |documents: &BTreeMap<String, ClaimDocument>| {
        documents[&publisher.state.lock().held.id].generation
    };
    let generation = held(&before);

    let deadline = soon();
    let error = publisher.wait_window(7, || {}).unwrap_err();
    assert!(error.contains("did not apply the claim for window 7"));
    drop(deadline);

    omniwm.settle();
    publisher.wait_window(7, || {}).unwrap();
    publisher.wait_window(8, || {}).unwrap();
    let after = documents(temp.path());
    assert_eq!((holding(&after, 7), holding(&after, 8)), (2, 2));
    // OmniWM reads the files one by one: the one that names both never changes.
    assert_eq!((held(&after), generation), (1, 1));

    publisher.close(Instant::now() + Duration::from_secs(1));
    assert!(documents(temp.path()).is_empty());
}

/// A launch claims its window several times while it shows on the user's
/// screen, so only the first wait may spend a `TURN`.
#[test]
fn only_the_first_wait_beside_a_window_that_never_settles_is_slow() {
    let temp = root();
    let publisher = publisher(temp.path());
    let _omniwm = FakeOmniWM::start(temp.path(), Duration::ZERO, Some((7, Unsettled::Silent)));
    let mut claims = beside_a_hidden_popup();
    sync(&publisher, &claims);
    publisher.wait_window(8, || {}).unwrap();

    let started = Instant::now();
    for _ in 0..4 {
        claims.release(8);
        sync(&publisher, &claims);
        claims.claim(8, 5);
        sync(&publisher, &claims);
        publisher.wait_window(8, || {}).unwrap();
    }
    let took = started.elapsed();
    assert!(took < 4 * publisher::TURN, "{took:?}");
}

#[test]
fn waits_for_a_window_that_never_settles_let_the_others_through() {
    let temp = root();
    let publisher = publisher(temp.path());
    let _omniwm = FakeOmniWM::start(temp.path(), Duration::ZERO, Some((7, Unsettled::Silent)));
    sync(&publisher, &beside_a_hidden_popup());

    std::thread::scope(|scope| {
        for _ in 0..3 {
            scope.spawn(|| publisher.wait_window(7, || {}).unwrap_err());
        }
        std::thread::sleep(Duration::from_millis(50));
        let window = scope.spawn(|| publisher.wait_window(8, || {}));
        let owner = scope.spawn(|| {
            publisher
                .reserve_window_owner(99)
                .map(|owner| owner.is_some())
        });
        window.join().unwrap().unwrap();
        assert_eq!(owner.join().unwrap(), Ok(true));
    });
}

#[test]
fn a_reopened_window_is_claimed_anew_and_the_other_one_stays_claimed() {
    let temp = root();
    let publisher = publisher(temp.path());
    let _omniwm = FakeOmniWM::start(temp.path(), Duration::ZERO, Some((7, Unsettled::Reopened)));
    sync(&publisher, &beside_a_hidden_popup());
    let _deadline = within(Duration::from_secs(3));
    publisher.wait_window(7, || {}).unwrap();
    publisher.wait_window(8, || {}).unwrap();
}

/// `OmniWM` has refused the window before the wait, and drops a pass when a
/// newer file lands: the wait's first turn comes before this one ends.
#[test]
fn a_reopened_window_is_claimed_anew_by_a_slow_omniwm() {
    let temp = root();
    let publisher = publisher(temp.path());
    let slow = publisher::TURN + Duration::from_millis(100);
    let _omniwm = FakeOmniWM::start(temp.path(), slow, Some((7, Unsettled::Reopened)));
    sync(&publisher, &claims());
    let windows = publisher.state.lock().windows.id.clone();
    eventually(|| read_ack(temp.path(), &windows).is_some());
    publisher.wait_window(7, || {}).unwrap();
}

/// Another window's late turn leaves this one to the held file alone.
#[test]
fn a_reopened_window_is_claimed_anew_in_the_held_file_too() {
    let temp = root();
    let publisher = publisher(temp.path());
    let _omniwm = FakeOmniWM::start(temp.path(), Duration::ZERO, Some((7, Unsettled::Reopened)));
    sync(&publisher, &claims());
    publisher.wait_window(7, || {}).unwrap();
    let held = publisher.state.lock().held.id.clone();
    eventually(|| {
        let names = documents(temp.path())[&held]
            .windows
            .iter()
            .any(|w| w.id == 7);
        names && read_ack(temp.path(), &held).is_some_and(|ack| ack.window_skip(7).is_none())
    });
}

fn eventually(holds: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    while !holds() {
        assert!(Instant::now() < end, "not within 5 s");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_window_refused_twice_stays_refused() {
    let temp = root();
    let publisher = publisher(temp.path());
    let _omniwm = FakeOmniWM::start(temp.path(), Duration::ZERO, Some((7, Unsettled::Refused)));
    sync(&publisher, &claims());
    let error = publisher.wait_window(7, || {}).unwrap_err();
    assert!(error.contains("refused the claim for window 7: windowNotPresent"));
}

/// A launch beside the hidden pop-up set every window aside. What claimed
/// them then went, with `OmniWM`'s session or by a withdrawal.
#[test]
fn a_window_set_aside_comes_back_after_a_new_session_or_a_withdrawal() {
    let new_session = r#"{"protocol":"omniwm.external-claims","versions":[1],"session":"SESSION-B",
        "claimsDirectory":"v1/claims","windowOwnerReservations":true}"#;
    for restarts in [true, false] {
        let temp = root();
        let publisher = publisher(temp.path());
        let omniwm = FakeOmniWM::start(temp.path(), Duration::ZERO, Some((7, Unsettled::Silent)));
        sync(&publisher, &beside_a_hidden_popup());
        drop(publisher.reserve_window_owner(99).unwrap());
        assert_eq!(publisher.state.lock().aside.len(), 2);

        omniwm.settle();
        if restarts {
            fs_err::write(temp.path().join("capability.json"), new_session).unwrap();
        } else {
            publisher.withdraw();
        }
        let _deadline = within(Duration::from_secs(2));
        publisher.wait_window(8, || {}).unwrap();
        publisher.wait_window(7, || {}).unwrap();
    }
}

/// The next app holds the windows from the hand-over on, set aside or not.
#[test]
fn a_hand_over_names_the_windows_set_aside_too() {
    let temp = root();
    let publisher = publisher(temp.path());
    let _omniwm = FakeOmniWM::start(temp.path(), Duration::ZERO, Some((7, Unsettled::Silent)));
    sync(&publisher, &beside_a_hidden_popup());
    publisher.wait_window(8, || {}).unwrap();

    let handed = publisher.hand_over(std::process::id());
    publisher.close(Instant::now() + Duration::from_secs(1));
    let left = documents(temp.path());
    assert!(left.keys().all(|id| handed.contains(id)));
    for id in [7, 8] {
        assert!(left.values().any(|d| d.windows.contains(&window(id, 99))));
    }
}
