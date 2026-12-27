use super::*;

#[test]
fn same_session_recovery_requires_acked_withdrawal_before_pid_reuse() {
    let temp = root();
    let path = temp.path();
    let publisher = Publisher::with_running(path.to_owned(), Arc::new(|| vec![None]));
    let mut claims = Claims::new();
    claims.add_display(5);
    claims.claim(7, 5);
    let sync = |claims: &Claims, pid| {
        sync_from_claims_with(&publisher, claims, || Some([(7, pid)].into()), |_| None).unwrap();
        claim_file(path, &publisher)
    };
    let original = sync(&claims, 100);
    assert_eq!(original.windows, vec![window(7, 100)]);
    let id = original.producer.id.clone();
    write_ack(path, &id, &original, vec![]);
    let capability = path.join("capability.json");
    let offline = path.join("offline");
    fs_err::rename(&capability, &offline).unwrap();
    claims.release(7);
    sync(&claims, 100);
    claims.claim(7, 5);
    sync(&claims, 200);
    fs_err::rename(offline, capability).unwrap();
    let withdrawal = sync(&claims, 200);
    assert_eq!(withdrawal.session, "SESSION-A");
    assert_eq!(withdrawal.windows, vec![]);
    assert!(withdrawal.generation > original.generation);
    assert!(sync(&claims, 200).windows.is_empty());
    write_ack(path, &id, &withdrawal, vec![]);
    assert_eq!(sync(&claims, 200).windows, vec![window(7, 200)]);
}

#[test]
fn new_session_recovery_allows_pid_reuse_immediately() {
    let temp = root();
    let (publisher, mut claims) = recover_after(temp.path(), |claims| {
        claims.release(7);
    });
    claims.claim(7, 5);
    sync_from_claims_with(&publisher, &claims, || Some([(7, 200)].into()), |_| None).unwrap();
    let document = claim_file(temp.path(), &publisher);
    assert_eq!(document.session, "SESSION-B");
    assert_eq!(document.windows, vec![window(7, 200)]);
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
    let document = display_file(temp.path(), &publisher);
    assert_eq!(document.session, "SESSION-B");
    assert_eq!(
        document.displays,
        vec![DisplayClaim {
            id: 5,
            uuid: Some("NEW".into())
        }]
    );
}

fn stale_publisher(path: &Path) -> Arc<Publisher> {
    Arc::new(Publisher::with_running(
        path.to_owned(),
        Arc::new(restarted),
    ))
}

#[test]
fn stale_capability_is_unavailable() {
    let temp = root();
    assert!(!provider_available_with(
        read_capability(temp.path()).as_ref(),
        restarted
    ));
}

#[test]
fn stale_capability_status_is_off() {
    let temp = root();
    assert_eq!(
        provider_status(read_capability_raw(temp.path()), &restarted()),
        Some(Status::Off)
    );
}

#[test]
fn stale_capability_skips_watch() {
    let temp = root();
    watch_tick(temp.path(), &stale_publisher(temp.path()), || {
        panic!("unexpected sync")
    });
}

#[test]
fn stale_capability_skips_inventory() {
    let temp = root();
    sync_from_claims_with(
        &stale_publisher(temp.path()),
        &Claims::new(),
        || panic!("unexpected scan"),
        |_| None,
    )
    .unwrap();
}

#[test]
fn stale_capability_skips_publication_and_reservations() {
    let temp = root();
    let publisher = stale_publisher(temp.path());
    for part in [Part::Displays, Part::Windows] {
        assert!(publisher.publish(part).unwrap().is_none());
    }
    assert!(publisher.reserve_display("Agent", 1).unwrap().is_none());
    assert!(matches!(publisher.reserve_window_owner(99), Ok(None)));
    let client = publisher.state.lock();
    assert_eq!(
        (client.displays.generation, client.windows.generation),
        (0, 0)
    );
}

#[test]
fn stale_capability_after_restart_ends_wait() {
    let temp = root();
    let restart = Arc::new(AtomicBool::new(false));
    let flag = restart.clone();
    let publisher = Publisher::with_running(
        temp.path().to_owned(),
        Arc::new(move || {
            if flag.load(Ordering::Acquire) {
                restarted()
            } else {
                vec![None]
            }
        }),
    );
    publisher.state.lock().desired.windows.push(window(9, 99));
    publisher.publish(Part::Windows).unwrap().unwrap();
    let error = publisher
        .wait_window(9, || restart.store(true, Ordering::Release))
        .unwrap_err();
    assert!(error.contains("became unavailable"), "{error}");
}

/// The lookup by bundle id comes back empty once while `OmniWM` runs.
#[test]
fn an_instance_a_lookup_misses_runs_until_its_process_ends() {
    let start = |seconds| StartTime {
        seconds,
        microseconds: 0,
    };
    let mut seen = BTreeMap::new();
    let alive = |pid| (pid == 7).then_some(start(100));
    assert_eq!(
        still_running(&mut seen, vec![(7, None)], alive),
        [Some(start(100))]
    );
    assert_eq!(
        still_running(&mut seen, Vec::new(), alive),
        [Some(start(100))]
    );

    // Another process has its pid now.
    assert!(still_running(&mut seen, Vec::new(), |_| Some(start(200))).is_empty());
    assert!(still_running(&mut seen, Vec::new(), alive).is_empty());

    // A start time only AppKit knows is still one instance.
    assert_eq!(
        still_running(&mut seen, vec![(8, Some(start(300)))], alive),
        [Some(start(300))]
    );
}
