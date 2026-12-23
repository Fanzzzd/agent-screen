use super::*;
use alloc::vec;

fn document() -> ClaimDocument {
    ClaimDocument {
        protocol: PROTOCOL.into(),
        version: VERSION,
        session: "5A687D68-7F73-4702-B9C1-813B36804EF2".into(),
        producer: ProducerIdentity {
            id: "4E2BD994-4F81-47B0-A31A-C1E17A58B392".into(),
            pid: 7421,
            start_time: StartTime {
                seconds: 1_790_000_000,
                microseconds: 123_456,
            },
            name: Some("Agent Screen".into()),
        },
        generation: 12,
        display_reservations: vec![DisplayReservation {
            token: "E8F22EAC-AC44-40B9-AF78-565F67174C91".into(),
            vendor_id: 0x5353,
            product_id: 1,
            serial_number: 32,
            name: "Agent Screen 4 E8F22EAC".into(),
        }],
        displays: vec![DisplayClaim {
            id: 42,
            uuid: Some("D732D7B2-D1B1-4EAA-990B-7E059EE5F394".into()),
        }],
        windows: vec![WindowClaim {
            id: 9001,
            owner_pid: 8123,
        }],
        window_owner_reservations: vec![WindowOwnerReservation {
            token: "6F1C20D4-37AE-42EF-BDDF-4E4387939DE6".into(),
            owner_pid: 7422,
        }],
    }
}

#[test]
fn the_wire_names_match_the_swift_provider() {
    let json = document().json();
    for field in [
        "\"protocol\":\"omniwm.external-claims\"",
        "\"version\":1",
        "\"startTime\":{\"seconds\":1790000000,\"microseconds\":123456}",
        "\"displayReservations\":[{\"token\"",
        "\"vendorID\":21331",
        "\"productID\":1",
        "\"serialNumber\":32",
        "\"displayReservations\"",
        "\"displays\":[{\"id\":42",
        "\"windows\":[{\"id\":9001,\"ownerPID\":8123}]",
        "\"windowOwnerReservations\":[{\"token\":\"6F1C20D4-37AE-42EF-BDDF-4E4387939DE6\",\"ownerPID\":7422}]",
    ] {
        assert!(json.contains(field), "missing {field} in {json}");
    }
}

#[test]
fn an_ack_requires_every_part_of_the_generation_identity() {
    let ack: Acknowledgement = serde_json::from_str(
        r#"{
          "protocol":"omniwm.external-claims","version":1,
          "session":"5A687D68-7F73-4702-B9C1-813B36804EF2",
          "producerID":"4E2BD994-4F81-47B0-A31A-C1E17A58B392",
          "generation":12,"state":"applied",
          "skipped":[{"kind":"window","id":9001,"ownerPID":8123,"reason":"windowNotPresent"}]
        }"#,
    )
    .unwrap();
    assert!(ack.is_applied(
        "5A687D68-7F73-4702-B9C1-813B36804EF2",
        "4E2BD994-4F81-47B0-A31A-C1E17A58B392",
        12
    ));
    assert!(!ack.is_applied(
        "5A687D68-7F73-4702-B9C1-813B36804EF2",
        "4E2BD994-4F81-47B0-A31A-C1E17A58B392",
        11
    ));
    assert_eq!(ack.window_skip(9001, 8123), Some("windowNotPresent"));
    assert_eq!(ack.window_skip(9001, 1), None);
}

#[test]
fn an_incomplete_capability_grants_nothing() {
    let capability: Capability = serde_json::from_str(
        r#"{"protocol":"omniwm.external-claims","versions":[1],
            "session":"S","claimsDirectory":"v1/claims"}"#,
    )
    .unwrap();
    assert!(capability.supports_version());
    assert!(!capability.window_owner_reservations);
    let with_owners: Capability = serde_json::from_str(
        r#"{"protocol":"omniwm.external-claims","versions":[1],
            "session":"S","claimsDirectory":"v1/claims",
            "windowOwnerReservations":true}"#,
    )
    .unwrap();
    assert!(with_owners.window_owner_reservations);
    let mut other = capability;
    other.versions = vec![2];
    assert!(!other.supports_version());
    other.versions = vec![1];
    other.claims_directory = "v2/claims".into();
    assert!(!other.supports_version());
}

#[test]
fn generated_identities_use_the_protocol_spellings() {
    assert_eq!(
        uuid_v4([
            0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd,
            0xee, 0xff,
        ]),
        "00112233-4455-4677-8899-AABBCCDDEEFF"
    );
    assert_eq!(short_nonce([0x7c, 0x4b, 0xe1, 0x9a]), "7C4BE19A");
}

#[test]
fn stale_capability_requires_all_instances_to_be_newer() {
    let start = Some(StartTime {
        seconds: 10,
        microseconds: 123_456,
    });
    let older = Some(StartTime {
        seconds: 8,
        microseconds: 0,
    });
    let file = Some(Duration::from_secs(9));
    assert!(!capability_is_current(file, &[]));
    assert!(!capability_is_current(file, &[start]));
    assert!(!capability_is_current(file, &[start, start]));
    assert!(capability_is_current(file, &[start, older]));
    assert!(capability_is_current(file, &[start, None]));
    assert!(capability_is_current(None, &[start]));
}

#[test]
fn stale_capability_respects_timestamp_precision() {
    let current = |ns| {
        capability_is_current(
            Some(Duration::new(10, ns)),
            &[Some(StartTime {
                seconds: 10,
                microseconds: 123_456,
            })],
        )
    };
    assert!(current(0));
    assert!(!current(123_455_999));
    assert!(current(123_456_000));
    assert!(current(123_456_001));
}
