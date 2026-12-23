use super::fs::{ack_path, claim_path};
use super::*;
use agent_screen_model::inventory::{AGENT_PRODUCT, AGENT_VENDOR};
use agent_screen_model::omniwm_claims::{
    Acknowledgement, ClaimDocument, DisplayClaim, DisplayReservation, PROTOCOL, SkippedResource,
    VERSION, WindowClaim, WindowOwnerReservation,
};
use std::cell::Cell;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

fn root() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    fs_err::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    for rel in ["v1", "v1/claims", "v1/acks"] {
        let dir = root.path().join(rel);
        fs_err::create_dir_all(&dir).unwrap();
        fs_err::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    fs_err::write(
        root.path().join("capability.json"),
        r#"{"protocol":"omniwm.external-claims","versions":[1],
            "session":"SESSION-A","claimsDirectory":"v1/claims",
            "windowOwnerReservations":true}"#,
    )
    .unwrap();
    root
}

fn claim_file(root: &Path, publisher: &Publisher) -> ClaimDocument {
    let id = publisher.state.lock().id.clone();
    serde_json::from_slice(&fs_err::read(claim_path(root, "v1/claims", &id)).unwrap()).unwrap()
}

fn write_ack(root: &Path, id: &str, document: &ClaimDocument, skipped: Vec<SkippedResource>) {
    let ack = Acknowledgement {
        protocol: PROTOCOL.into(),
        version: VERSION,
        session: document.session.clone(),
        producer_id: id.into(),
        generation: document.generation,
        state: "applied".into(),
        skipped,
    };
    fs_err::write(ack_path(root, id), serde_json::to_vec(&ack).unwrap()).unwrap();
}

#[test]
fn a_capability_without_a_running_provider_does_not_gate_actions() {
    let root = root();
    let capability = read_capability(root.path()).unwrap();
    assert!(!provider_available_with(Some(&capability), Vec::new));
    assert!(provider_available_with(Some(&capability), || vec![None]));
    let checked_running = Cell::new(false);
    assert!(!provider_available_with(None, || {
        checked_running.set(true);
        vec![None]
    }));
    assert!(
        !checked_running.get(),
        "available() must check capability before running-app lookup"
    );
    assert_eq!(provider_status(Some(capability), &[]), None);
    assert_eq!(provider_status(None, &[None]), Some(Status::Off));
}

struct FakeProvider {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl FakeProvider {
    fn start(root: &Path, id: &str) -> Self {
        Self::start_with_delay(root, id, Duration::ZERO)
    }

    fn start_with_delay(root: &Path, id: &str, delay: Duration) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let path = root.to_path_buf();
        let id = id.to_string();
        let thread = std::thread::spawn(move || {
            let mut answered = 0;
            while !stop2.load(Ordering::Acquire) {
                if let Ok(bytes) = fs_err::read(claim_path(&path, "v1/claims", &id))
                    && let Ok(document) = serde_json::from_slice::<ClaimDocument>(&bytes)
                    && document.generation > answered
                {
                    std::thread::sleep(delay);
                    let ack = Acknowledgement {
                        protocol: PROTOCOL.into(),
                        version: VERSION,
                        session: document.session.clone(),
                        producer_id: id.clone(),
                        generation: document.generation,
                        state: "applied".into(),
                        skipped: Vec::new(),
                    };
                    fs_err::write(ack_path(&path, &id), serde_json::to_vec(&ack).unwrap()).unwrap();
                    answered = document.generation;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        Self {
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for FakeProvider {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            thread.join().unwrap();
        }
    }
}

fn window(id: u32, owner: i32) -> WindowClaim {
    WindowClaim {
        id,
        owner_pid: owner,
    }
}

#[test]
fn a_document_is_written_atomically_with_mode_0600() {
    let temp = root();
    let publisher = Arc::new(Publisher::with_running(
        temp.path().to_path_buf(),
        Arc::new(|| vec![None]),
    ));
    let id = publisher.state.lock().id.clone();
    {
        let mut client = publisher.state.lock();
        client.desired.windows.push(window(7, 99));
    }
    assert_eq!(publisher.publish().unwrap().unwrap().1, 1);
    let path = claim_path(temp.path(), "v1/claims", &id);
    let metadata = fs_err::metadata(&path).unwrap();
    assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
    let document: ClaimDocument = serde_json::from_slice(&fs_err::read(&path).unwrap()).unwrap();
    assert_eq!(document.producer.id, id);
    assert_eq!(document.producer.name.as_deref(), Some("Agent Screen"));
    assert_eq!(
        document.producer.pid,
        i32::try_from(std::process::id()).unwrap()
    );
    assert_eq!(document.producer.start_time, own_start_time());
    assert_eq!(document.windows, vec![window(7, 99)]);
    assert!(
        fs_err::read_dir(temp.path().join("v1/claims"))
            .unwrap()
            .all(|entry| !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with('.'))
    );
}

#[test]
fn display_nonces_are_fresh_uppercase_hex() {
    let first = nonce();
    let second = nonce();
    assert_eq!(first.len(), 8);
    assert!(first.bytes().all(|byte| byte.is_ascii_hexdigit()));
    assert_ne!(first, second);
}

#[test]
fn an_unchanged_desire_is_not_written_again() {
    let temp = root();
    let publisher = Arc::new(Publisher::with_running(
        temp.path().to_path_buf(),
        Arc::new(|| vec![None]),
    ));
    {
        let mut client = publisher.state.lock();
        client.desired.windows.push(window(7, 99));
    }
    assert_eq!(publisher.publish().unwrap().unwrap().1, 1);
    let first = fs_err::read(claim_path(
        temp.path(),
        "v1/claims",
        &publisher.state.lock().id,
    ))
    .unwrap();
    assert_eq!(publisher.publish().unwrap().unwrap().1, 1);
    assert_eq!(
        fs_err::read(claim_path(
            temp.path(),
            "v1/claims",
            &publisher.state.lock().id
        ))
        .unwrap(),
        first
    );
    publisher.state.lock().desired.windows.push(window(8, 99));
    assert_eq!(publisher.publish().unwrap().unwrap().1, 2);
}

#[test]
fn a_new_capability_session_rewrites_the_current_ownership() {
    let temp = root();
    let publisher = Arc::new(Publisher::with_running(
        temp.path().to_path_buf(),
        Arc::new(|| vec![None]),
    ));
    publisher.state.lock().desired.windows.push(window(7, 99));
    publisher.publish().unwrap();
    fs_err::write(
        temp.path().join("capability.json"),
        r#"{"protocol":"omniwm.external-claims","versions":[1],
            "session":"SESSION-B","claimsDirectory":"v1/claims"}"#,
    )
    .unwrap();
    assert_eq!(
        publisher.publish().unwrap().unwrap(),
        ("SESSION-B".into(), 2)
    );
    let document = claim_file(temp.path(), &publisher);
    assert_eq!(document.session, "SESSION-B");
    assert_eq!(document.generation, 2);
    assert_eq!(document.windows, vec![window(7, 99)]);
}

#[test]
fn a_watch_tick_skips_inactive_scans_and_publishes_the_new_session_only() {
    let temp = root();
    let running = Arc::new(AtomicBool::new(true));
    let flag = Arc::clone(&running);
    let running_checks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted_running_checks = Arc::clone(&running_checks);
    let publisher = Publisher::with_running(
        temp.path().to_path_buf(),
        Arc::new(move || {
            counted_running_checks.fetch_add(1, Ordering::Relaxed);
            if flag.load(Ordering::Acquire) {
                vec![None]
            } else {
                vec![]
            }
        }),
    );
    let owners: Option<std::collections::HashMap<u32, i32>> =
        Some(std::collections::HashMap::from([(7, 99), (8, 99)]));
    let mut claims = Claims::new();
    claims.add_display(5);
    claims.claim(7, 5);
    let scans = Cell::new(0);
    let tick = |claims: &Claims| {
        watch_tick(temp.path(), &publisher, || {
            scans.set(scans.get() + 1);
            sync_with_inventory(&publisher, claims, owners.clone())
        });
    };

    tick(&claims);
    assert_eq!(scans.get(), 1);
    assert_eq!(
        claim_file(temp.path(), &publisher).windows,
        vec![window(7, 99)]
    );

    running.store(false, Ordering::Release);
    claims.release(7);
    claims.claim(8, 5);
    tick(&claims);
    assert_eq!(scans.get(), 1);
    let document = claim_file(temp.path(), &publisher);
    assert_eq!(document.session, "SESSION-A");
    assert_eq!(document.windows, vec![window(7, 99)]);

    running.store(true, Ordering::Release);
    fs_err::write(
        temp.path().join("capability.json"),
        r#"{"protocol":"omniwm.external-claims","versions":[1],
            "session":"SESSION-B","claimsDirectory":"v1/claims"}"#,
    )
    .unwrap();
    tick(&claims);
    assert_eq!(scans.get(), 2);
    let document = claim_file(temp.path(), &publisher);
    assert_eq!(document.session, "SESSION-B");
    assert_eq!(document.windows, vec![window(8, 99)]);

    fs_err::write(
        temp.path().join("capability.json"),
        r#"{"protocol":"omniwm.external-claims","versions":[1],
            "session":"SESSION-C","claimsDirectory":"v1/claims"}"#,
    )
    .unwrap();
    tick(&claims);
    assert_eq!(scans.get(), 3);
    let document = claim_file(temp.path(), &publisher);
    assert_eq!(document.session, "SESSION-C");
    assert_eq!(document.windows, vec![window(8, 99)]);

    fs_err::remove_file(temp.path().join("capability.json")).unwrap();
    let checks_before_missing_capability = running_checks.load(Ordering::Relaxed);
    tick(&claims);
    assert_eq!(scans.get(), 3);
    assert_eq!(
        running_checks.load(Ordering::Relaxed),
        checks_before_missing_capability
    );

    fs_err::write(
        temp.path().join("capability.json"),
        r#"{"protocol":"omniwm.external-claims","versions":[1],
            "session":"SESSION-C","claimsDirectory":"v1/claims"}"#,
    )
    .unwrap();
    claims.release(8);
    tick(&claims);
    assert_eq!(scans.get(), 4);
    assert!(claim_file(temp.path(), &publisher).windows.is_empty());
}

#[test]
fn withdrawing_the_capability_removes_authority_and_delete_removes_the_file() {
    let temp = root();
    let publisher = Arc::new(Publisher::with_running(
        temp.path().to_path_buf(),
        Arc::new(|| vec![None]),
    ));
    let id = publisher.state.lock().id.clone();
    publisher.state.lock().desired.windows.push(window(7, 99));
    publisher.publish().unwrap();
    fs_err::remove_file(temp.path().join("capability.json")).unwrap();
    assert!(publisher.publish().unwrap().is_none());
    assert_eq!(
        publisher.wait_window(7, || {}).unwrap_err(),
        "OmniWM external claims became unavailable; the action needs its acknowledgement and did not run"
    );
    delete_for_test(&publisher);
    assert!(!claim_path(temp.path(), "v1/claims", &id).exists());
}

// The global delete removes the global publisher's file, so tests use the same operation on
// their local publisher.
fn delete_for_test(publisher: &Publisher) {
    let client = publisher.state.lock();
    let path = claim_path(&client.root, "v1/claims", &client.id);
    fs_err::remove_file(path).unwrap();
}

#[test]
fn a_reservation_waits_for_an_ack_then_confirms_with_id_and_uuid() {
    let temp = root();
    let publisher = Arc::new(Publisher::with_running(
        temp.path().to_path_buf(),
        Arc::new(|| vec![None]),
    ));
    let id = publisher.state.lock().id.clone();
    let provider = FakeProvider::start(temp.path(), &id);
    let mut reservation = publisher
        .reserve_display("Agent Screen 1 7C4BE19A", 32)
        .unwrap()
        .unwrap();
    let first = claim_file(temp.path(), &publisher);
    assert_eq!(
        first.display_reservations,
        vec![DisplayReservation {
            token: reservation.token().into(),
            vendor_id: AGENT_VENDOR,
            product_id: AGENT_PRODUCT,
            serial_number: 32,
            name: "Agent Screen 1 7C4BE19A".into(),
        }]
    );
    {
        let mut client = publisher.state.lock();
        client.desired.displays.push(DisplayClaim {
            id: 42,
            uuid: Some("D732D7B2-D1B1-4EAA-990B-7E059EE5F394".into()),
        });
    }
    assert_eq!(publisher.publish().unwrap().unwrap().1, 2);
    publisher.wait_display(42, reservation.token()).unwrap();
    let confirmed = claim_file(temp.path(), &publisher);
    assert_eq!(confirmed.display_reservations.len(), 1);
    assert_eq!(confirmed.displays.len(), 1);
    publisher.release_reservation(reservation.token());
    reservation.armed = false;
    let after = claim_file(temp.path(), &publisher);
    assert!(after.display_reservations.is_empty());
    assert_eq!(after.displays.len(), 1);
    drop(provider);
}

#[test]
fn a_skipped_reservation_refuses_the_display_and_cleans_up() {
    let temp = root();
    let publisher = Arc::new(Publisher::with_running(
        temp.path().to_path_buf(),
        Arc::new(|| vec![None]),
    ));
    let id = publisher.state.lock().id.clone();
    let provider = FakeProvider::start(temp.path(), &id);
    let reservation = publisher
        .reserve_display("Agent Screen 1 7C4BE19A", 32)
        .unwrap();
    let token = reservation.as_ref().unwrap().token().to_string();
    drop(provider);
    let doc = claim_file(temp.path(), &publisher);
    assert_eq!(doc.generation, 1);
    // A skipped reservation is produced for the next generation, as OmniWM does for a
    // conflicting token.
    {
        let mut client = publisher.state.lock();
        client.desired.windows.push(window(5, 99));
    }
    publisher.publish().unwrap();
    let doc = claim_file(temp.path(), &publisher);
    write_ack(
        temp.path(),
        &id,
        &doc,
        vec![SkippedResource {
            kind: "reservation".into(),
            id: None,
            owner_pid: None,
            token: Some(token.clone()),
            reason: "ambiguousDisplayReservation".into(),
        }],
    );
    let error = publisher.wait_reservation(&token).unwrap_err();
    assert!(error.contains("ambiguousDisplayReservation"), "{error}");
    publisher.release_reservation(&token);
    reservation.unwrap().armed = false;
    assert!(publisher.state.lock().desired.reservations.is_empty());
}

#[test]
fn a_skipped_window_ack_refuses_the_wait() {
    let temp = root();
    let publisher = Arc::new(Publisher::with_running(
        temp.path().to_path_buf(),
        Arc::new(|| vec![None]),
    ));
    let id = publisher.state.lock().id.clone();
    publisher.state.lock().desired.windows.push(window(7, 99));
    publisher.publish().unwrap();
    let document = claim_file(temp.path(), &publisher);
    write_ack(
        temp.path(),
        &id,
        &document,
        vec![SkippedResource {
            kind: "window".into(),
            id: Some(7),
            owner_pid: Some(99),
            token: None,
            reason: "windowNotPresent".into(),
        }],
    );
    let error = publisher.wait_window(7, || {}).unwrap_err();
    assert!(error.contains("windowNotPresent"), "{error}");
}

#[test]
fn a_skipped_main_display_refuses_the_display_wait() {
    let temp = root();
    let publisher = Arc::new(Publisher::with_running(
        temp.path().to_path_buf(),
        Arc::new(|| vec![None]),
    ));
    let id = publisher.state.lock().id.clone();
    {
        let mut client = publisher.state.lock();
        client.desired.reservations.push(DisplayReservation {
            token: "TOKEN".into(),
            vendor_id: AGENT_VENDOR,
            product_id: AGENT_PRODUCT,
            serial_number: 32,
            name: "Agent Screen 1 TOKEN".into(),
        });
        client.desired.displays.push(DisplayClaim {
            id: 1,
            uuid: Some("D732D7B2-D1B1-4EAA-990B-7E059EE5F394".into()),
        });
    }
    publisher.publish().unwrap();
    let document = claim_file(temp.path(), &publisher);
    write_ack(
        temp.path(),
        &id,
        &document,
        vec![SkippedResource {
            kind: "display".into(),
            id: Some(1),
            owner_pid: None,
            token: None,
            reason: "mainDisplay".into(),
        }],
    );
    let error = publisher.wait_display(1, "TOKEN").unwrap_err();
    assert!(error.contains("mainDisplay"), "{error}");
}

#[test]
fn a_dropped_reservation_removes_its_token() {
    let temp = root();
    let publisher = Arc::new(Publisher::with_running(
        temp.path().to_path_buf(),
        Arc::new(|| vec![None]),
    ));
    let id = publisher.state.lock().id.clone();
    let provider = FakeProvider::start(temp.path(), &id);
    let reservation = publisher
        .reserve_display("Agent Screen 1 7C4BE19A", 32)
        .unwrap()
        .unwrap();
    assert_eq!(
        claim_file(temp.path(), &publisher)
            .display_reservations
            .len(),
        1
    );
    drop(reservation);
    let after = claim_file(temp.path(), &publisher);
    assert!(after.display_reservations.is_empty());
    assert_eq!(after.generation, 2);
    drop(provider);
}

#[test]
fn a_window_owner_reservation_waits_and_is_removed_on_drop() {
    let temp = root();
    let publisher = Arc::new(Publisher::with_running(
        temp.path().to_path_buf(),
        Arc::new(|| vec![None]),
    ));
    let id = publisher.state.lock().id.clone();
    let provider = FakeProvider::start(temp.path(), &id);
    let reservation = publisher.reserve_window_owner(4242).unwrap().unwrap();
    let document = claim_file(temp.path(), &publisher);
    assert_eq!(document.window_owner_reservations.len(), 1);
    assert_eq!(document.window_owner_reservations[0].owner_pid, 4242);
    let generation = document.generation;
    drop(reservation);
    let after = claim_file(temp.path(), &publisher);
    assert!(after.window_owner_reservations.is_empty());
    assert_eq!(after.generation, generation + 1);
    drop(provider);
}

#[test]
fn a_provider_without_window_owner_reservations_does_not_make_one() {
    let temp = root();
    fs_err::write(
        temp.path().join("capability.json"),
        r#"{"protocol":"omniwm.external-claims","versions":[1],
            "session":"SESSION-A","claimsDirectory":"v1/claims"}"#,
    )
    .unwrap();
    let publisher = Arc::new(Publisher::with_running(
        temp.path().to_path_buf(),
        Arc::new(|| vec![None]),
    ));
    assert!(publisher.reserve_window_owner(4242).unwrap().is_none());
    assert!(
        publisher
            .state
            .lock()
            .desired
            .window_owner_reservations
            .is_empty()
    );
}

#[test]
fn a_wait_survives_a_delayed_acknowledgement() {
    let temp = root();
    let publisher = Arc::new(Publisher::with_running(
        temp.path().to_path_buf(),
        Arc::new(|| vec![None]),
    ));
    let id = publisher.state.lock().id.clone();
    publisher.state.lock().desired.windows.push(window(8, 99));
    publisher.publish().unwrap();
    let provider = FakeProvider::start_with_delay(temp.path(), &id, Duration::from_millis(200));
    let started = Instant::now();
    publisher.wait_window(8, || {}).unwrap();
    assert!(started.elapsed() >= Duration::from_millis(200));
    drop(provider);
}

#[test]
fn a_wait_fails_when_omniwm_stops_running() {
    let temp = root();
    let running = Arc::new(AtomicBool::new(true));
    let flag = Arc::clone(&running);
    let publisher = Arc::new(Publisher::with_running(
        temp.path().to_path_buf(),
        Arc::new(move || {
            if flag.load(Ordering::Acquire) {
                vec![None]
            } else {
                vec![]
            }
        }),
    ));
    publisher.state.lock().desired.windows.push(window(9, 99));
    publisher.publish().unwrap();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        running.store(false, Ordering::Release);
    });
    let error = publisher.wait_window(9, || {}).unwrap_err();
    assert!(error.contains("stopped running"), "{error}");
}

#[test]
fn failed_inventory_enumeration_keeps_the_published_window_claims() {
    let temp = root();
    let publisher = Publisher::with_running(temp.path().to_path_buf(), Arc::new(|| vec![None]));
    let id = publisher.state.lock().id.clone();
    publisher.state.lock().desired.windows.push(window(7, 99));
    publisher.publish().unwrap();
    let before = fs_err::read(claim_path(temp.path(), "v1/claims", &id)).unwrap();
    let mut claims = Claims::new();
    claims.add_display(5);
    sync_with_inventory(&publisher, &claims, None).unwrap();
    assert_eq!(
        fs_err::read(claim_path(temp.path(), "v1/claims", &id)).unwrap(),
        before
    );
    assert_eq!(
        claim_file(temp.path(), &publisher).windows,
        vec![window(7, 99)]
    );
}

#[test]
fn a_claim_file_write_failure_reaches_the_shared_publisher() {
    let temp = root();
    let publisher = Publisher::with_running(temp.path().to_path_buf(), Arc::new(|| vec![None]));
    let id = publisher.state.lock().id.clone();
    let path = claim_path(temp.path(), "v1/claims", &id);
    fs_err::create_dir(&path).unwrap();
    let mut claims = Claims::new();
    claims.add_display(5);
    claims.claim(7, 5);
    let error = sync_with_inventory(
        &publisher,
        &claims,
        Some(std::collections::HashMap::from([(7, 99)])),
    )
    .unwrap_err();
    assert!(error.contains("could not write"), "{error}");
    assert!(publisher.state.lock().last.is_none());
}

#[test]
fn a_skipped_window_owner_reservation_refuses_the_wait() {
    let temp = root();
    let publisher = Arc::new(Publisher::with_running(
        temp.path().to_path_buf(),
        Arc::new(|| vec![None]),
    ));
    let id = publisher.state.lock().id.clone();
    publisher
        .state
        .lock()
        .desired
        .window_owner_reservations
        .push(WindowOwnerReservation {
            token: "OWNER-TOKEN".into(),
            owner_pid: 4242,
        });
    publisher.publish().unwrap();
    let document = claim_file(temp.path(), &publisher);
    write_ack(
        temp.path(),
        &id,
        &document,
        vec![SkippedResource {
            kind: "reservation".into(),
            id: None,
            owner_pid: None,
            token: Some("OWNER-TOKEN".into()),
            reason: "ownerInstanceUnavailable".into(),
        }],
    );
    let error = publisher.wait_window_owner("OWNER-TOKEN").unwrap_err();
    assert!(
        matches!(error, publisher::WaitError::Refused(ref message) if message.contains("ownerInstanceUnavailable")),
        "{error:?}"
    );
}

fn restarted() -> Vec<Option<StartTime>> {
    vec![Some(StartTime {
        seconds: 4_000_000_000,
        microseconds: 0,
    })]
}

#[path = "stale_tests.rs"]
mod stale_tests;

fn recover_after(path: &Path, change: impl FnOnce(&mut Claims)) -> (Arc<Publisher>, Claims) {
    let stale = Arc::new(AtomicBool::new(false));
    let flag = stale.clone();
    let publisher = Arc::new(Publisher::with_running(
        path.to_owned(),
        Arc::new(move || {
            if flag.load(Ordering::Acquire) {
                restarted()
            } else {
                vec![None]
            }
        }),
    ));
    let mut claims = Claims::new();
    claims.add_display(5);
    claims.claim(7, 5);
    sync_from_claims_with(
        &publisher,
        &claims,
        || Some([(7, 99)].into()),
        |_| Some("OLD".into()),
    )
    .unwrap();
    assert_eq!(claim_file(path, &publisher).windows, vec![window(7, 99)]);

    stale.store(true, Ordering::Release);
    change(&mut claims);
    sync_from_claims_with(
        &publisher,
        &claims,
        || panic!("unexpected scan"),
        |_| panic!("unexpected lookup"),
    )
    .unwrap();
    fs_err::write(
        path.join("capability.json"),
        r#"{"protocol":"omniwm.external-claims","versions":[1],
            "session":"SESSION-B","claimsDirectory":"v1/claims"}"#,
    )
    .unwrap();
    stale.store(false, Ordering::Release);
    (publisher, claims)
}

#[test]
fn recovery_reservation_omits_released_window() {
    let temp = root();
    let (publisher, _) = recover_after(temp.path(), |claims| {
        claims.release(7);
    });
    let id = publisher.state.lock().id.clone();
    let _provider = FakeProvider::start(temp.path(), &id);
    let _reservation = publisher
        .reserve_display("Agent Screen 1 7C4BE19A", 32)
        .unwrap()
        .unwrap();
    let document = claim_file(temp.path(), &publisher);
    assert_eq!(document.session, "SESSION-B");
    assert!(document.windows.is_empty(), "{:?}", document.windows);
    assert!(publisher.state.lock().active_window_owners.is_empty());
}

#[test]
fn recovery_resolves_uuid_for_reused_display_id() {
    let temp = root();
    let (publisher, mut claims) = recover_after(temp.path(), |claims| {
        claims.remove_display(5);
    });
    claims.add_display(5);
    sync_from_claims_with(
        &publisher,
        &claims,
        || Some(std::collections::HashMap::new()),
        |_| Some("NEW".into()),
    )
    .unwrap();
    let document = claim_file(temp.path(), &publisher);
    assert_eq!(document.session, "SESSION-B");
    assert_eq!(
        document.displays,
        vec![DisplayClaim {
            id: 5,
            uuid: Some("NEW".into())
        }]
    );
}
