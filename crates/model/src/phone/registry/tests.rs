use super::*;
use crate::model::Owner;
use crate::phone::PhoneCard;
use crate::phone::PhonePlatform;
use crate::phone::PhoneRoute;
use crate::phone::android_id;
use crate::phone::ios_usb_id;
use crate::phone::is_phone_handle;
use crate::phone::owner_matches;
use crate::phone::test_support::android_phone;
use crate::phone::test_support::mirroring;
use crate::phone::test_support::owner;
use crate::phone::test_support::registry;
use crate::phone::test_support::session;
use crate::phone::test_support::shown_ids;

#[test]
fn one_iphone_on_usb_and_in_mirroring_shows_once() {
    let usb = session("ios-usb:u", "fanzzzd", PhonePlatform::IosUsb, false);
    let mirror = mirroring("iPhone Mirroring", true);
    let phones = registry(&[&usb, &mirror]);
    assert_eq!(shown_ids(&phones), ["ios-mirror:default"]);
    assert_eq!(
        phones.same_phone("ios-usb:u").map(String::as_str),
        Some("ios-mirror:default")
    );
    assert_eq!(
        phones.same_phone("ios-mirror:default").map(String::as_str),
        Some("ios-usb:u")
    );
    let usb_ready = session("ios-usb:u", "fanzzzd", PhonePlatform::IosUsb, true);
    let phones = registry(&[&usb_ready, &mirror]);
    assert_eq!(shown_ids(&phones), ["ios-usb:u"]);
    // Neither ready: the phone that is plugged in.
    let phones = registry(&[&usb, &mirroring("iPhone Mirroring", false)]);
    assert_eq!(shown_ids(&phones), ["ios-usb:u"]);
}

#[test]
fn the_entry_an_agent_uses_stays_shown() {
    let mut usb = session("ios-usb:u", "fanzzzd", PhonePlatform::IosUsb, true);
    let mut mirror = mirroring("iPhone Mirroring", true);
    mirror.owner = Some(owner("s1", "Codex", 1));
    let phones = registry(&[&usb, &mirror]);
    assert_eq!(shown_ids(&phones), ["ios-mirror:default"]);
    usb.owner = Some(owner("s2", "Claude", 2));
    let phones = registry(&[&usb, &mirror]);
    assert_eq!(shown_ids(&phones).len(), 2);
}

#[test]
fn phone_handles_are_stable_and_apart_from_display_ids() {
    let mut phones = Phones::default();
    let a = phones.handle("android:one");
    let b = phones.handle("ios-sim:two");
    assert_ne!(a, b);
    assert_eq!(phones.handle("android:one"), a);
    assert!(is_phone_handle(a) && is_phone_handle(b));
    assert!(!is_phone_handle(1) && !is_phone_handle(69_732_928));
    assert_eq!(phones.by_handle(b).map(String::as_str), Some("ios-sim:two"));
    assert_eq!(phones.by_handle(a + 7), None);
    // A phone that went away and came back keeps its handle.
    phones.sync(vec![]);
    assert_eq!(phones.handle("ios-sim:two"), b);
}

#[test]
fn phones_registry_preserves_state_across_sync_and_handles_takeover() {
    let mut reg = Phones::default();
    let emu = android_phone("emulator-5640", false);
    let id = emu.id.clone();
    reg.sync(vec![emu.clone()]);
    assert_eq!(reg.ordered().len(), 1);

    reg.attach(&id, owner("s1", "Claude Code", 10), None)
        .unwrap();
    assert!(reg.begin_takeover(&id));
    assert!(reg.get(&id).unwrap().takeover);
    assert!(reg.request_control(&id, "ready to continue".into()));

    // Re-syncing keeps ownership & takeover intact.
    reg.sync(vec![emu]);
    let p = reg.get(&id).unwrap();
    assert!(p.takeover);
    assert_eq!(p.session_key(), Some("s1"));
    assert_eq!(p.control_request.as_deref(), Some("ready to continue"));

    // Hand back clears takeover and control request.
    assert!(reg.end_takeover(&id));
    assert!(!reg.get(&id).unwrap().takeover);
    assert!(reg.get(&id).unwrap().control_request.is_none());

    // Disconnecting the connection releases ownership.
    let released = reg.release_connection(10);
    assert_eq!(released, vec![id.clone()]);
    assert!(reg.get(&id).unwrap().owner.is_none());

    // User detach marks kept.
    reg.attach(&id, owner("s2", "Codex", 11), None).unwrap();
    assert!(reg.detach(&id, true));
    assert!(reg.kept.contains(&id));
}

#[test]
#[expect(
    clippy::cognitive_complexity,
    reason = "one scenario walks every card a phone can show"
)]
fn phone_help_and_control_requests_reach_the_card_like_a_displays() {
    let mut reg = Phones::default();
    let a = android_phone("a", true);
    let b = android_phone("b", false);
    let (ia, ib) = (a.id.clone(), b.id.clone());
    reg.sync(vec![a, b]);
    assert_eq!(reg.card(None), None);
    // Help needs a live session.
    assert!(!reg.request_help(&ia, "Sign in".into(), vec![]));
    reg.attach(&ia, owner("s1", "Codex", 1), None).unwrap();
    reg.attach(&ib, owner("s2", "Claude Code", 2), None)
        .unwrap();
    assert!(reg.request_help(&ia, "Sign in".into(), vec![]));
    assert_eq!(reg.card(None), Some(PhoneCard::Help(ia.clone())));
    assert_eq!(reg.asking_count(), 1);
    // The Viewer showing that phone hides the card, as for a display.
    assert_eq!(reg.card(Some(&ia)), None);
    // Later puts it off; the count still holds it; a new ask brings it back.
    assert!(reg.put_off_help(&ia));
    assert_eq!(reg.card(None), None);
    assert_eq!(reg.asking_count(), 1);
    assert!(reg.request_help(&ia, "Sign in again".into(), vec![]));
    assert_eq!(reg.card(None), Some(PhoneCard::Help(ia.clone())));
    // A Takeover answers it on hand-back: the card steps aside.
    assert!(reg.begin_takeover(&ia));
    assert_eq!(reg.card(None), None);
    // A Control Request comes first, beside the Viewer too.
    assert!(reg.begin_takeover(&ib));
    assert!(reg.request_control(&ib, "Done?".into()));
    assert_eq!(reg.card(Some(&ib)), Some(PhoneCard::Control(ib.clone())));
    assert_eq!(reg.asking_count(), 2);
    // Keep Control drops the request and keeps the Takeover.
    assert!(reg.keep_control(&ib));
    assert!(reg.get(&ib).unwrap().takeover);
    assert_eq!(reg.card(None), None);
    // Hand-back clears the help it answered.
    assert!(reg.end_takeover(&ia));
    assert_eq!(reg.asking_count(), 0);
    // An access request outranks them all.
    reg.enqueue_request(
        ia.clone(),
        "Pixel 9".into(),
        PhonePlatform::Android,
        true,
        owner("s3", "Gemini", 3),
        None,
        false,
        None,
    );
    assert!(reg.request_help(&ib, "Look".into(), vec![]));
    assert!(matches!(reg.card(None), Some(PhoneCard::Access(_))));
}

#[test]
fn was_owned_by_prefers_session_key_over_shared_connection() {
    let mut phones = Phones::default();
    let info = android_phone("p1", true);
    let id = info.id.clone();
    phones.sync(vec![info]);
    let owner_t = Owner {
        session_key: "session-t".into(),
        client: "Codex".into(),
        title: "T".into(),
        connection: 42,
    };
    phones.attach(&id, owner_t, None).unwrap();

    // Detached by `end_display` or user: distinct session `s` sharing the
    // SAME connection 42 must NOT match `was_owned_by`.
    assert!(phones.detach(&id, false));
    assert!(phones.was_owned_by(&id, "session-t", 42));
    assert!(phones.was_owned_by(&id, "session-t", 99));
    assert!(!phones.was_owned_by(&id, "session-s", 42));

    // Same after unplug (`sync` removing the phone).
    phones.sync(vec![]);
    assert!(phones.was_owned_by(&id, "session-t", 42));
    assert!(!phones.was_owned_by(&id, "session-s", 42));

    // Live authorization helper enforces the same session_key precedence.
    assert!(owner_matches("session-t", 42, "session-t", 42));
    assert!(owner_matches("session-t", 42, "session-t", 99));
    assert!(!owner_matches("session-t", 42, "session-s", 42));
    assert!(owner_matches("", 42, "", 42));
    assert!(!owner_matches("", 42, "", 99));
}

#[test]
fn unnamed_sessions_on_separate_connections_get_distinct_attachments() {
    let mut phones = Phones::default();
    let info = android_phone("emu-1", false);
    let id = info.id.clone();
    phones.sync(vec![info]);
    let first = phones.attach(&id, owner("", "Agent", 1), None).unwrap();
    assert!(phones.begin_takeover(&id));
    let second = phones.attach(&id, owner("", "Agent", 2), None).unwrap();
    assert_ne!(first.generation, second.generation);
    assert!(!phones.get(&id).unwrap().takeover);
}

#[test]
fn phone_attachment_id_bumps_across_same_session_detach_and_reattach() {
    let mut phones = Phones::default();
    let info = android_phone("p1", true);
    let id = info.id.clone();
    phones.sync(vec![info]);
    let owner_t = Owner {
        session_key: "session-t".into(),
        client: "Codex".into(),
        title: "T".into(),
        connection: 42,
    };
    let first = phones.attach(&id, owner_t.clone(), None).unwrap();
    assert!(first.generation > 0);
    // Re-attaching the same already-attached session keeps its generation.
    let reused = phones.attach(&id, owner_t.clone(), None).unwrap();
    assert_eq!(reused.generation, first.generation);
    // Detaching clears attachment_id; re-attaching even the SAME session
    // gets a strictly newer generation so stale in-flight captures fail.
    assert!(phones.detach(&id, false));
    assert_eq!(phones.get(&id).unwrap().attachment_id, 0);
    let second = phones.attach(&id, owner_t, None).unwrap();
    assert!(second.generation > first.generation);
}

#[test]
fn phone_attachment_persists_and_clears_negotiation_intent() {
    let mut phones = Phones::default();
    let info = PhoneInfo {
        id: "android:emu-5554".into(),
        platform: PhonePlatform::Android,
        route: PhoneRoute::Adb,
        name: "Pixel".into(),
        serial: "emu-5554".into(),
        os_version: Some("15".into()),
        screen_size: (1080, 2400),
        available: true,
        status_note: None,
        is_physical: false,
    };
    phones.sync(vec![info.clone()]);
    let o1 = Owner {
        session_key: "s1".into(),
        client: "Codex".into(),
        title: "Run".into(),
        connection: 1,
    };
    phones.attach(&info.id, o1.clone(), None).unwrap();
    phones.set_intent(&info.id, Some("login check".into()), Some(15));
    let p = phones.get(&info.id).unwrap();
    assert_eq!(p.purpose.as_deref(), Some("login check"));
    assert_eq!(p.expect_secs, Some(15));
    let j = p.to_json();
    assert_eq!(j["route"], "adb");
    assert_eq!(j["attachedTo"]["purpose"], "login check");
    assert_eq!(j["attachedTo"]["expectSeconds"], 15);

    // Same-session reattach preserves prior intent if not overwritten.
    phones.attach(&info.id, o1, None).unwrap();
    let p = phones.get(&info.id).unwrap();
    assert_eq!(p.purpose.as_deref(), Some("login check"));
    assert_eq!(p.expect_secs, Some(15));

    // New session clears previous session's intent.
    let o2 = Owner {
        session_key: "s2".into(),
        client: "Claude".into(),
        title: "Next".into(),
        connection: 2,
    };
    phones.attach(&info.id, o2, None).unwrap();
    let p = phones.get(&info.id).unwrap();
    assert_eq!(p.purpose, None);
    assert_eq!(p.expect_secs, None);

    // Detach also clears intent.
    phones.set_intent(&info.id, Some("tap".into()), Some(5));
    phones.detach(&info.id, false);
    let p = phones.get(&info.id).unwrap();
    assert_eq!(p.purpose, None);
    assert_eq!(p.expect_secs, None);
}

#[test]
fn coredevice_replug_keeps_only_the_original_live_attachment_across_fast_scans() {
    let mut phone = session("ios-usb:one", "iPhone", PhonePlatform::IosUsb, true);
    phone.info.route = PhoneRoute::IosCoreDevice;
    let mut phones = registry(&[&phone]);
    let id = &phone.info.id;
    phones.attach(id, owner("agent", "Agent", 7), None).unwrap();
    let generation = phones.get(id).unwrap().attachment_id;
    for now in 1..=300 {
        assert!(phones.sync_with_grace(vec![], 3, now).is_empty());
        assert!(phones.is_absent(id));
        assert!(!phones.get(id).unwrap().info.available);
    }
    phones.sync_with_grace(vec![phone.info.clone()], 3, REPLUG_WINDOW_MS);
    assert!(!phones.is_absent(id));
    let restored = phones.get(id).unwrap();
    assert!(restored.info.available);
    assert!(restored.held_by("agent", 7));
    assert_eq!(restored.attachment_id, generation);
}

#[test]
fn coredevice_replug_expires_even_between_scans_and_respects_explicit_disconnect() {
    let mut phone = session("ios-usb:one", "iPhone", PhonePlatform::IosUsb, true);
    phone.info.route = PhoneRoute::IosCoreDevice;
    let id = &phone.info.id;
    for returns in [true, false] {
        let mut phones = registry(&[&phone]);
        phones.attach(id, owner("agent", "Agent", 7), None).unwrap();
        phones.sync_with_grace(vec![], 3, 100);
        let snapshot = if returns {
            vec![phone.info.clone()]
        } else {
            vec![]
        };
        assert_eq!(
            phones.sync_with_grace(snapshot, 3, 100 + REPLUG_WINDOW_MS),
            vec![id.clone()]
        );
        assert_eq!(
            phones.get(id).map(PhoneSession::is_live),
            returns.then_some(false)
        );
    }
    let mut phones = registry(&[&phone]);
    phones.attach(id, owner("agent", "Agent", 7), None).unwrap();
    for now in 0..4 {
        phones.sync_with_grace(vec![], 3, now);
    }
    phones.detach(id, true);
    assert_eq!(phones.sync_with_grace(vec![], 3, 5), vec![id.clone()]);
    assert!(phones.kept.contains(id));
}

#[test]
fn sync_with_grace_holds_transient_misses_and_evicts_on_limit() {
    let mut phones = Phones::default();
    let info = PhoneInfo {
        id: android_id("SER1"),
        platform: PhonePlatform::Android,
        route: PhoneRoute::Adb,
        name: "Pixel".into(),
        serial: "SER1".into(),
        os_version: Some("15".into()),
        screen_size: (1080, 2400),
        available: true,
        status_note: None,
        is_physical: true,
    };
    assert!(phones.sync_with_grace(vec![info.clone()], 3, 0).is_empty());
    assert!(
        phones
            .attach(&info.id, owner("sess-1", "Claude", 1), None)
            .is_ok()
    );
    assert!(phones.begin_takeover(&info.id));

    // Miss #1 and #2: preserved with available=false, owner & takeover intact.
    assert!(phones.sync_with_grace(vec![], 3, 0).is_empty());
    let s1 = phones.get(&info.id).expect("kept on miss 1");
    assert!(!s1.info.available);
    assert!(s1.is_live());
    assert!(s1.takeover);

    assert!(phones.sync_with_grace(vec![], 3, 0).is_empty());
    let s2 = phones.get(&info.id).expect("kept on miss 2");
    assert!(!s2.info.available);
    assert!(s2.is_live());

    // Recovery before miss #3 restores availability and resets miss counter.
    assert!(phones.sync_with_grace(vec![info.clone()], 3, 0).is_empty());
    let recovered = phones.get(&info.id).expect("recovered");
    assert!(recovered.info.available);
    assert!(recovered.info.status_note.is_none());
    assert!(recovered.is_live());
    assert!(recovered.takeover);

    // Fresh 3 consecutive misses now evict on the 3rd miss.
    assert!(phones.sync_with_grace(vec![], 3, 0).is_empty());
    assert!(phones.sync_with_grace(vec![], 3, 0).is_empty());
    assert_eq!(phones.sync_with_grace(vec![], 3, 0), vec![info.id.clone()]);
    assert!(phones.get(&info.id).is_none());
}

#[test]
fn sync_with_grace_evicts_dismissed_phone_immediately_when_absent() {
    let mut phones = Phones::default();
    let info = PhoneInfo {
        id: ios_usb_id("UDID-1"),
        platform: PhonePlatform::IosUsb,
        route: PhoneRoute::IosCoreDevice,
        name: "iPhone".into(),
        serial: "UDID-1".into(),
        os_version: Some("18.2".into()),
        screen_size: (1179, 2556),
        available: true,
        status_note: None,
        is_physical: true,
    };
    phones.sync_with_grace(vec![info.clone()], 3, 0);
    phones.dismiss(&info.id);
    assert_eq!(phones.sync_with_grace(vec![], 3, 0), vec![info.id.clone()]);
    assert!(phones.get(&info.id).is_none());
}

#[test]
fn a_lost_connection_lists_the_phone_unavailable_until_discovery_sees_it_ready() {
    // #452: discovery called the iPhone ready, the attach's first
    // screenshot found its USB connection gone.
    let mut phones = Phones::default();
    let info = PhoneInfo {
        id: ios_usb_id("u1"),
        platform: PhonePlatform::IosUsb,
        route: PhoneRoute::IosCoreDevice,
        name: "iPhone".into(),
        serial: "u1".into(),
        os_version: Some("27.0".into()),
        screen_size: (1206, 2622),
        available: true,
        status_note: None,
        is_physical: true,
    };
    assert!(phones.sync_with_grace(vec![info.clone()], 3, 0).is_empty());
    let attempt = phones
        .attach(&info.id, owner("s", "Codex", 1), None)
        .unwrap();
    let reason = "USB connection lost: gone";
    assert_eq!(
        phones.finish_usb_attach(&info.id, attempt, 1, Some(reason)),
        Err(crate::phone::UsbAttachError::Disconnect(reason.into()))
    );
    assert!(phones.detach(&info.id, false));
    let lost = phones.get(&info.id).expect("still listed");
    assert!(!lost.info.available);
    assert_eq!(
        lost.info.status_note.as_deref(),
        Some("USB connection lost: gone")
    );
    // The next discovery that sees it ready lists it again.
    assert!(phones.sync_with_grace(vec![info.clone()], 3, 0).is_empty());
    let back = phones.get(&info.id).expect("back");
    assert!(back.info.available);
    assert!(back.info.status_note.is_none());
}

#[test]
fn retiring_an_explicitly_removed_route_invalidates_prior_handles() {
    let mut phones = Phones::default();
    let old = phones.handle("android:phone");
    phones.retire_handle("android:phone");
    let new = phones.handle("android:phone");
    assert_ne!(old, new);
    assert!(phones.by_handle(old).is_none());
    assert_eq!(
        phones.by_handle(new).map(String::as_str),
        Some("android:phone")
    );
}

#[test]
fn window_scoped_mirror_does_not_guess_from_name_or_usb_count() {
    let usb = session("ios-usb:u", "Phone", PhonePlatform::IosUsb, true);
    let mut mirror = mirroring("iPhone Mirroring (Phone)", true);
    mirror.info.id = "ios-mirror:window:100-200".into();
    let phones = registry(&[&usb, &mirror]);
    assert_eq!(phones.shown().len(), 2);
    assert!(phones.same_phone(&usb.info.id).is_none());
}
