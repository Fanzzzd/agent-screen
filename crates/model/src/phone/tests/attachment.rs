use super::*;

#[test]
fn usb_attach_rechecks_readiness_after_approval() {
    let mut usb = session("ios-usb:a", "iPhone", PhonePlatform::IosUsb, true);
    let mut phones = registry(&[&usb]);
    // The selected phone is still listed, but USB dropped while the card was open.
    usb.info.available = false;
    usb.info.status_note = Some("USB connection lost".into());
    phones.sync(vec![usb.info.clone()]);

    let result = phones.attach(&usb.info.id, owner("s", "Codex", 1), None);
    assert!(
        result.is_err(),
        "attached an unavailable iPhone: {result:?}"
    );
    assert!(phones.get(&usb.info.id).unwrap().owner.is_none());
}

#[test]
fn usb_attach_rolls_back_only_the_new_owner_on_first_shot_disconnect() {
    let usb = session("ios-usb:a", "iPhone", PhonePlatform::IosUsb, true);
    let id = &usb.info.id;
    let mut phones = registry(&[&usb]);
    let handle = phones.handle(id);
    for reused in [false, true] {
        phones.sync(vec![usb.info.clone()]);
        let generation = phones.attach(id, owner("s", "Codex", 1), None).unwrap();
        if reused {
            assert_eq!(
                phones.attach(id, owner("s", "Codex", 1), None),
                Ok(generation)
            );
        }
        let reason = "USB connection lost";
        assert_eq!(
            phones.finish_usb_attach(id, generation, reused, Some(reason)),
            Err(reason.into())
        );
        let phone = phones.get(id).unwrap();
        assert!(!phone.info.available);
        assert_eq!(phone.info.status_note.as_deref(), Some(reason));
        assert_eq!(phone.owner.is_some(), reused);
        assert!(!phones.kept.contains(id));
        assert_eq!(phones.handle(id), handle);
    }
}

#[test]
fn usb_attach_ignores_a_stale_first_shot_and_honors_new_discovery() {
    let mut usb = session("ios-usb:a", "iPhone", PhonePlatform::IosUsb, true);
    let id = &usb.info.id;
    let mut phones = registry(&[&usb]);
    let old = phones.attach(id, owner("s", "Codex", 1), None).unwrap();
    phones.detach(id, false);
    let current = phones.attach(id, owner("s", "Codex", 1), None).unwrap();
    assert!(
        phones
            .finish_usb_attach(id, old, false, Some("lost"))
            .is_err()
    );
    assert!(phones.get(id).unwrap().info.available);
    assert_eq!(phones.finish_usb_attach(id, current, false, None), Ok(()));

    usb.info.available = false;
    usb.info.status_note = Some("USB connection lost".into());
    phones.sync(vec![usb.info.clone()]);
    assert_eq!(
        phones.finish_usb_attach(id, current, false, None),
        Err("USB connection lost".into())
    );
    assert!(phones.get(id).unwrap().owner.is_none());
}

#[test]
fn phone_attachment_persists_and_clears_negotiation_intent() {
    let mut phones = Phones::default();
    let info = PhoneInfo {
        id: "android:emu-5554".into(),
        platform: PhonePlatform::Android,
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
