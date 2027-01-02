use super::fs::{
    ProducerLiveness, ack_path, claim_path, create_exclusive_temp, read_ack, read_capability,
    read_capability_raw, sweep_dead_in, write_atomic,
};
use super::publisher::format_wait_budget;
use super::*;
use crate::mac::claims::gate::Gate;
use agent_screen_model::omniwm_claims::{
    Acknowledgement, ClaimDocument, PROTOCOL, ProducerIdentity, StartTime, VERSION, WindowClaim,
};
use std::cell::Cell;
use std::collections::HashMap;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn secure_root() -> tempfile::TempDir {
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

fn read_doc(root: &Path, publisher: &Publisher, part: Part) -> ClaimDocument {
    let id = publisher.state.lock().producer(part).id.clone();
    serde_json::from_slice(&fs_err::read(claim_path(root, "v1/claims", &id)).unwrap()).unwrap()
}

fn write_applied_ack(root: &Path, id: &str, doc: &ClaimDocument) {
    let ack = Acknowledgement {
        protocol: PROTOCOL.into(),
        version: VERSION,
        session: doc.session.clone(),
        producer_id: id.into(),
        generation: doc.generation,
        state: "applied".into(),
        skipped: Vec::new(),
    };
    fs_err::write(ack_path(root, id), serde_json::to_vec(&ack).unwrap()).unwrap();
}

#[test]
fn write_atomic_rejects_symlink_dirs_loose_modes_and_destination_symlinks() {
    let temp = secure_root();
    let victim = temp.path().join("victim.txt");
    fs_err::write(&victim, b"untouched").unwrap();

    // Pre-existing predictable `.producer.tmp` symlink must never be followed or truncated.
    let predictable_tmp = temp.path().join("v1/claims/.PRODUCER.tmp");
    symlink(&victim, &predictable_tmp).unwrap();
    write_atomic(temp.path(), "v1/claims", "PRODUCER", b"{}", &Gate::new()).unwrap();
    assert_eq!(fs_err::read(&victim).unwrap(), b"untouched");

    // Direct exclusive temp creation on a symlink must fail without touching its target.
    assert!(create_exclusive_temp(&predictable_tmp).is_err());
    assert_eq!(fs_err::read(&victim).unwrap(), b"untouched");

    // Destination symlink is rejected.
    let dest_link = temp.path().join("v1/claims/LINKED.json");
    symlink(&victim, &dest_link).unwrap();
    let err = write_atomic(temp.path(), "v1/claims", "LINKED", b"{}", &Gate::new()).unwrap_err();
    assert!(err.contains("symlink"), "{err}");
    assert_eq!(fs_err::read(&victim).unwrap(), b"untouched");

    // Loose directory mode (0755) is rejected.
    fs_err::set_permissions(
        temp.path().join("v1/claims"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let err = write_atomic(temp.path(), "v1/claims", "PRODUCER", b"{}", &Gate::new()).unwrap_err();
    assert!(err.contains("0755"), "{err}");

    // Symlinked claims directory is rejected.
    let real_dir = tempfile::tempdir().unwrap();
    fs_err::set_permissions(real_dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    fs_err::remove_dir_all(temp.path().join("v1/claims")).unwrap();
    symlink(real_dir.path(), temp.path().join("v1/claims")).unwrap();
    let err = write_atomic(temp.path(), "v1/claims", "PRODUCER", b"{}", &Gate::new()).unwrap_err();
    assert!(err.contains("symlink"), "{err}");
}

#[test]
fn capability_and_ack_reads_reject_symlinks_and_loose_directories() {
    let temp = secure_root();
    let outside = tempfile::tempdir().unwrap();
    let real_cap = outside.path().join("cap.json");
    fs_err::write(
        &real_cap,
        r#"{"protocol":"omniwm.external-claims","versions":[1],
            "session":"SESSION-A","claimsDirectory":"v1/claims"}"#,
    )
    .unwrap();

    // Symlink capability.json must be rejected.
    fs_err::remove_file(temp.path().join("capability.json")).unwrap();
    symlink(&real_cap, temp.path().join("capability.json")).unwrap();
    assert!(read_capability_raw(temp.path()).is_none());
    assert!(read_capability(temp.path()).is_none());

    // Restore regular capability.json.
    fs_err::remove_file(temp.path().join("capability.json")).unwrap();
    fs_err::copy(&real_cap, temp.path().join("capability.json")).unwrap();
    assert!(read_capability(temp.path()).is_some());

    // Symlink ack file must be rejected.
    let real_ack = outside.path().join("ack.json");
    let ack = Acknowledgement {
        protocol: PROTOCOL.into(),
        version: VERSION,
        session: "SESSION-A".into(),
        producer_id: "PROD-1".into(),
        generation: 1,
        state: "applied".into(),
        skipped: Vec::new(),
    };
    fs_err::write(&real_ack, serde_json::to_vec(&ack).unwrap()).unwrap();
    symlink(&real_ack, ack_path(temp.path(), "PROD-1")).unwrap();
    assert!(read_ack(temp.path(), "PROD-1").is_none());

    // Regular ack file in 0700 dir succeeds, then fails if acks dir is 0755.
    fs_err::remove_file(ack_path(temp.path(), "PROD-1")).unwrap();
    fs_err::copy(&real_ack, ack_path(temp.path(), "PROD-1")).unwrap();
    assert!(read_ack(temp.path(), "PROD-1").is_some());
    fs_err::set_permissions(
        temp.path().join("v1/acks"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    assert!(read_ack(temp.path(), "PROD-1").is_none());
}

#[test]
fn reused_window_id_with_different_pid_requires_acked_withdrawal_first() {
    let temp = secure_root();
    let publisher = Publisher::with_running(temp.path().to_path_buf(), Arc::new(|| vec![None]));
    let id = publisher.state.lock().windows.id.clone();

    let mut claims = Claims::new();
    claims.add_display(5);
    claims.claim(7, 5);

    // Gen 1: claim window 7 owned by PID 100.
    sync_with_inventory(&publisher, &claims, Some(HashMap::from([(7, 100)]))).unwrap();
    let gen1 = read_doc(temp.path(), &publisher, Part::Windows);
    assert_eq!(gen1.generation, 1);
    assert_eq!(
        gen1.windows,
        vec![WindowClaim {
            id: 7,
            owner_pid: 100
        }]
    );
    write_applied_ack(temp.path(), &id, &gen1);

    // Same window ID 7 is now owned by PID 200: must withdraw first, never inherit PID 100's claim.
    sync_with_inventory(&publisher, &claims, Some(HashMap::from([(7, 200)]))).unwrap();
    let gen2 = read_doc(temp.path(), &publisher, Part::Windows);
    assert_eq!(gen2.generation, 2);
    assert!(
        gen2.windows.is_empty(),
        "PID change must withdraw old claim before publishing replacement"
    );

    // Repeated sync before withdrawal is acknowledged must keep window 7 withdrawn.
    sync_with_inventory(&publisher, &claims, Some(HashMap::from([(7, 200)]))).unwrap();
    let still_gen2 = read_doc(temp.path(), &publisher, Part::Windows);
    assert_eq!(still_gen2.generation, 2);
    assert!(still_gen2.windows.is_empty());

    // Once OmniWM acknowledges gen 2's withdrawal, replacement claim for PID 200 can publish.
    write_applied_ack(temp.path(), &id, &gen2);
    sync_with_inventory(&publisher, &claims, Some(HashMap::from([(7, 200)]))).unwrap();
    let gen3 = read_doc(temp.path(), &publisher, Part::Windows);
    assert_eq!(gen3.generation, 3);
    assert_eq!(
        gen3.windows,
        vec![WindowClaim {
            id: 7,
            owner_pid: 200
        }]
    );
}

#[test]
fn sync_from_claims_skips_window_scan_without_capability() {
    let temp = secure_root();
    fs_err::remove_file(temp.path().join("capability.json")).unwrap();
    let publisher = Publisher::with_running(temp.path().to_path_buf(), Arc::new(|| vec![None]));
    let mut claims = Claims::new();
    claims.add_display(5);
    claims.claim(7, 5);
    let scanned = Cell::new(false);
    sync_from_claims_with(
        &publisher,
        &claims,
        || {
            scanned.set(true);
            Some(HashMap::from([(7, 100)]))
        },
        |_| None,
    )
    .unwrap();
    assert!(
        !scanned.get(),
        "sync_from_claims must return early without scanning windows when capability is absent"
    );
}

#[test]
fn display_uuid_cache_does_not_pin_none_permanently() {
    let temp = secure_root();
    let publisher = Publisher::with_running(temp.path().to_path_buf(), Arc::new(|| vec![None]));
    let mut claims = Claims::new();
    claims.add_display(42);
    let calls = Cell::new(0usize);
    let lookup = |_| {
        let n = calls.get() + 1;
        calls.set(n);
        (n >= 2).then(|| "UUID-42".to_string())
    };

    sync_with_inventory_and_uuids(&publisher, &claims, Some(HashMap::new()), lookup).unwrap();
    assert_eq!(
        read_doc(temp.path(), &publisher, Part::Displays).displays[0].uuid,
        None
    );

    sync_with_inventory_and_uuids(&publisher, &claims, Some(HashMap::new()), lookup).unwrap();
    assert_eq!(
        read_doc(temp.path(), &publisher, Part::Displays).displays[0]
            .uuid
            .as_deref(),
        Some("UUID-42")
    );
    assert_eq!(calls.get(), 2);

    // Once Some(uuid) is cached, subsequent syncs reuse it without re-querying.
    sync_with_inventory_and_uuids(&publisher, &claims, Some(HashMap::new()), lookup).unwrap();
    assert_eq!(calls.get(), 2);
}

#[test]
fn sweep_dead_removes_only_definitely_dead_agent_screen_claim_files() {
    let temp = secure_root();
    let make_doc = |id: &str, pid: i32, sec: u64, name: Option<&str>| ClaimDocument {
        protocol: PROTOCOL.into(),
        version: VERSION,
        session: "SESSION-A".into(),
        producer: ProducerIdentity {
            id: id.into(),
            pid,
            start_time: StartTime {
                seconds: sec,
                microseconds: 0,
            },
            name: name.map(str::to_owned),
        },
        generation: 1,
        display_reservations: Vec::new(),
        displays: Vec::new(),
        windows: Vec::new(),
        window_owner_reservations: Vec::new(),
    };
    let dead_path = claim_path(temp.path(), "v1/claims", "DEAD-PROD");
    let live_path = claim_path(temp.path(), "v1/claims", "LIVE-PROD");
    let unknown_path = claim_path(temp.path(), "v1/claims", "UNKNOWN-PROD");
    let other_path = claim_path(temp.path(), "v1/claims", "OTHER-TOOL");
    fs_err::write(
        &dead_path,
        make_doc("DEAD-PROD", 99999, 100, Some("Agent Screen")).json(),
    )
    .unwrap();
    fs_err::write(
        &live_path,
        make_doc("LIVE-PROD", 1234, 200, Some("Agent Screen")).json(),
    )
    .unwrap();
    fs_err::write(
        &unknown_path,
        make_doc("UNKNOWN-PROD", 5678, 300, Some("Agent Screen")).json(),
    )
    .unwrap();
    fs_err::write(
        &other_path,
        make_doc("OTHER-TOOL", 88888, 100, Some("Other App")).json(),
    )
    .unwrap();

    // Symlink in claims dir must not be followed or removed.
    let outside = temp.path().join("outside.json");
    fs_err::write(
        &outside,
        make_doc("LINK-PROD", 99999, 100, Some("Agent Screen")).json(),
    )
    .unwrap();
    let link_path = claim_path(temp.path(), "v1/claims", "LINK-PROD");
    symlink(&outside, &link_path).unwrap();

    let removed = sweep_dead_in(temp.path(), &[], |pid, start| match (pid, start.seconds) {
        (1234, 200) => ProducerLiveness::Alive,
        (5678, 300) => ProducerLiveness::Unknown,
        _ => ProducerLiveness::Dead,
    });
    assert_eq!(removed, 1);
    assert!(!dead_path.exists());
    assert!(live_path.exists());
    assert!(
        unknown_path.exists(),
        "indeterminate process liveness must preserve the claim file"
    );
    assert!(other_path.exists());
    assert!(link_path.symlink_metadata().is_ok());
    assert!(outside.exists());

    // Direct checks on classify_liveness transitions.
    let expected = StartTime {
        seconds: 200,
        microseconds: 5,
    };
    assert_eq!(
        classify_liveness(Some(expected), expected, None),
        ProducerLiveness::Alive
    );
    assert_eq!(
        classify_liveness(
            Some(StartTime {
                seconds: 201,
                microseconds: 0
            }),
            expected,
            None
        ),
        ProducerLiveness::Dead
    );
    assert_eq!(
        classify_liveness(None, expected, Some(libc::ESRCH)),
        ProducerLiveness::Dead
    );
    assert_eq!(
        classify_liveness(None, expected, Some(libc::EPERM)),
        ProducerLiveness::Unknown
    );
    assert_eq!(
        classify_liveness(None, expected, None),
        ProducerLiveness::Unknown
    );
}

#[test]
fn confirm_before_caps_wait_window_deadline_and_reports_actual_budget() {
    let temp = secure_root();
    let publisher = Publisher::with_running(temp.path().to_path_buf(), Arc::new(|| vec![None]));
    publisher.state.lock().desired.windows.push(WindowClaim {
        id: 7,
        owner_pid: 99,
    });
    publisher.publish(Part::Windows).unwrap();

    let started = Instant::now();
    let _budget = crate::mac::claims::confirm_before(started + Duration::from_millis(80));
    let err = publisher.wait_window(7, || {}).unwrap_err();
    assert!(err.contains("did not apply"), "{err}");
    assert!(
        !err.contains("within 5 s"),
        "capped timeout message must reflect capped budget, got: {err}"
    );
    assert!(
        err.contains("ms"),
        "sub-second capped timeout should report ms, got: {err}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "wait_window should honor confirm_before deadline, took {:?}",
        started.elapsed()
    );
    assert_eq!(format_wait_budget(Duration::from_secs(5)), "5 s");
    assert_eq!(format_wait_budget(Duration::from_millis(1500)), "1.5 s");
    assert_eq!(format_wait_budget(Duration::from_millis(80)), "80 ms");
    assert_eq!(format_wait_budget(Duration::ZERO), "0 ms");
}

#[test]
fn reserve_window_owner_distinguishes_transient_unavailability_from_refusal() {
    let temp = secure_root();
    let publisher = Arc::new(Publisher::with_running(
        temp.path().to_path_buf(),
        Arc::new({
            let claims = temp.path().join("v1/claims");
            move || {
                if fs_err::read_dir(&claims).unwrap().next().is_none() {
                    vec![None]
                } else {
                    vec![]
                }
            }
        }),
    ));
    let Err(err) = publisher.reserve_window_owner(4242) else {
        panic!("stopped OmniWM must fail reservation wait");
    };
    assert!(
        matches!(err, OwnerReservationError::Unavailable(_)),
        "stopped OmniWM must be Unavailable, not Refused: {err:?}"
    );
}
