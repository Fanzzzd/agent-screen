//! One unsettled window must not hold up displays, and startup must not spend
//! the acknowledgement budget. `FakeOmniWM` applies the whole claims directory
//! as `OmniWM` does: one slow pass at a time, dropped when a newer file lands.

use super::*;
use std::collections::{BTreeMap, HashMap};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Unsettled {
    /// `OmniWM` writes no acknowledgement for the producer.
    Silent,
    /// `OmniWM` acknowledges the generation and skips the window for now.
    Reported,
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
            let mut applied = Some((BTreeMap::new(), unsettled.is_some()));
            while !stopping.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(5));
                let hold = unsettled.filter(|_| !settling.load(Ordering::Acquire));
                let pass = (documents(&root), hold.is_some());
                if applied.as_ref() == Some(&pass) {
                    continue;
                }
                std::thread::sleep(apply);
                if documents(&root) != pass.0 {
                    continue;
                }
                for (id, document) in &pass.0 {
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
        Some((window, Unsettled::Reported)) => vec![SkippedResource {
            kind: "window".into(),
            id: Some(window.id),
            owner_pid: Some(window.owner_pid),
            token: None,
            reason: "windowNotSettled".into(),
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
    assert_eq!(documents.len(), 2);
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
    assert_eq!(withdrawn.len(), 2);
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
    assert_eq!(documents.len(), 2);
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
    let _deadline = soon();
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
fn quitting_and_the_dead_process_sweep_remove_both_files() {
    let temp = root();
    let running = publisher(temp.path());
    sync(&running, &claims());
    let own: Vec<_> = documents(temp.path()).into_keys().collect();
    let dead = publisher(temp.path());
    sync(&dead, &claims());
    assert_eq!(documents(temp.path()).len(), 4);

    let swept = sweep_dead_in(temp.path(), &own, |_, _| ProducerLiveness::Dead);
    assert_eq!(swept, 2);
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
    assert_eq!(files(), 2);
    publisher.state.lock().desired.windows.push(window(8, 99));
    std::thread::scope(|scope| {
        let mut writer = None;
        publisher.gate.put(
            || {
                writer = Some(scope.spawn(|| publisher.publish(Part::Windows)));
                while files() < 3 {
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
