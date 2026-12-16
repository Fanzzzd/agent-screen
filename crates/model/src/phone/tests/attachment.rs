use super::*;

#[test]
fn usb_attach_checks_the_live_route_after_a_probe_timeout_during_approval() {
    let mut usb = session("ios-usb:a", "iPhone", PhonePlatform::IosUsb, true);
    let mut phones = registry(&[&usb]);
    let id = &usb.info.id;
    usb.info.available = false;
    usb.info.status_note = Some("Discovery timed out".into());
    phones.sync(vec![usb.info.clone()]);

    let attempt = phones.attach(id, owner("s", "Codex", 1), None).unwrap();
    assert!(!phones.get(id).unwrap().info.available);
    phones.finish_usb_attach(id, attempt, 1, None).unwrap();
    let phone = phones.get(id).unwrap();
    assert!(phone.is_live() && phone.info.available);
    assert_eq!(phone.info.status_note, None);
}

#[test]
fn usb_attach_late_success_cannot_revive_a_newer_confirmed_loss() {
    let usb = session("ios-usb:a", "iPhone", PhonePlatform::IosUsb, true);
    let mut phones = registry(&[&usb]);
    let id = &usb.info.id;
    let a = phones.attach(id, owner("s", "Codex", 1), None).unwrap();
    let b = phones.attach(id, owner("s", "Codex", 1), None).unwrap();
    assert_eq!(
        phones.finish_usb_attach(id, b, 2, Some("lost")),
        Err(UsbAttachError::Keep("lost".into()))
    );
    assert_eq!(
        phones.finish_usb_attach(id, a, 1, None),
        Err(UsbAttachError::Disconnect("lost".into()))
    );
    assert!(phones.detach(id, false));
    let phone = phones.get(id).unwrap();
    assert!(!phone.is_live() && !phone.info.available);
    assert_eq!(phone.info.status_note.as_deref(), Some("lost"));
}

#[test]
fn usb_attach_late_success_preserves_a_confirmed_owner_and_the_newer_loss() {
    let usb = session("ios-usb:a", "iPhone", PhonePlatform::IosUsb, true);
    let mut phones = registry(&[&usb]);
    let id = &usb.info.id;
    let first = phones.attach(id, owner("s", "Codex", 1), None).unwrap();
    phones.finish_usb_attach(id, first, 1, None).unwrap();
    let a = phones.attach(id, owner("s", "Codex", 1), None).unwrap();
    let b = phones.attach(id, owner("s", "Codex", 1), None).unwrap();
    assert_eq!(
        phones.finish_usb_attach(id, b, 3, Some("lost")),
        Err(UsbAttachError::Keep("lost".into()))
    );
    // A discovery snapshot cannot turn the earlier shot into a live check.
    phones.sync(vec![usb.info.clone()]);
    assert_eq!(
        phones.finish_usb_attach(id, a, 2, None),
        Err(UsbAttachError::Keep("lost".into()))
    );
    let phone = phones.get(id).unwrap();
    assert!(phone.is_live() && !phone.info.available);
    assert_eq!(phone.info.status_note.as_deref(), Some("lost"));
}

#[test]
fn usb_attach_rechecks_readiness_after_approval() {
    let mut usb = session("ios-usb:a", "iPhone", PhonePlatform::IosUsb, true);
    let mut phones = registry(&[&usb]);
    // The selected phone is still listed, but USB dropped while the card was open.
    usb.info.available = false;
    usb.info.status_note = Some("USB connection lost".into());
    phones.sync(vec![usb.info.clone()]);

    let id = &usb.info.id;
    let attempt = phones.attach(id, owner("s", "Codex", 1), None).unwrap();
    assert_eq!(
        phones.finish_usb_attach(id, attempt, 1, Some("USB connection lost")),
        Err(UsbAttachError::Disconnect("USB connection lost".into()))
    );
    assert!(phones.detach(id, false));
    assert!(phones.get(id).unwrap().owner.is_none());
}

#[test]
fn usb_attach_refuses_a_phone_removed_during_approval() {
    let usb = session("ios-usb:a", "iPhone", PhonePlatform::IosUsb, true);
    let mut phones = registry(&[&usb]);
    phones.sync(vec![]);
    assert_eq!(
        phones.attach(&usb.info.id, owner("s", "Codex", 1), None),
        Err("phone not found".into())
    );
}

#[test]
fn usb_attach_failure_leaves_the_owner_for_core_disconnect() {
    let usb = session("ios-usb:a", "iPhone", PhonePlatform::IosUsb, true);
    let id = &usb.info.id;
    let mut phones = registry(&[&usb]);
    let attempt = phones.attach(id, owner("s", "Codex", 1), None).unwrap();
    let failure = phones.finish_usb_attach(id, attempt, 1, Some("lost"));
    assert_eq!(failure, Err(UsbAttachError::Disconnect("lost".into())));
    assert!(
        phones.detach(id, false),
        "Core must still own the disconnect"
    );
}

#[test]
fn usb_attach_late_failure_preserves_a_newer_same_session_success() {
    let usb = session("ios-usb:a", "iPhone", PhonePlatform::IosUsb, true);
    let id = &usb.info.id;
    let mut phones = registry(&[&usb]);
    let a = phones.attach(id, owner("s", "Codex", 1), None).unwrap();
    let b = phones.attach(id, owner("s", "Codex", 1), None).unwrap();
    assert_eq!(a.generation, b.generation);
    assert_ne!(a, b);
    phones.finish_usb_attach(id, b, 2, None).unwrap();
    assert_eq!(
        phones.finish_usb_attach(id, a, 1, Some("lost")),
        Err(UsbAttachError::Keep("lost".into()))
    );
    let phone = phones.get(id).unwrap();
    assert!(phone.is_live());
    assert!(phone.info.available);
    assert_eq!(phone.info.status_note, None);
}

#[test]
fn usb_attach_live_result_supersedes_a_background_probe_timeout() {
    let mut usb = session("ios-usb:a", "iPhone", PhonePlatform::IosUsb, true);
    let mut phones = registry(&[&usb]);
    let id = &usb.info.id;
    let attempt = phones.attach(id, owner("s", "Codex", 1), None).unwrap();
    usb.info.available = false;
    usb.info.status_note = Some("WebDriverAgent did not answer the discovery probe".into());
    phones.sync(vec![usb.info.clone()]);
    assert!(!phones.get(id).unwrap().info.available);
    assert!(phones.usb_needs_recheck(id, attempt, 1));
    phones.finish_usb_attach(id, attempt, 2, None).unwrap();
    let phone = phones.get(id).unwrap();
    assert!(phone.is_live() && phone.info.available);
    assert_eq!(phone.info.status_note, None);
}

#[test]
fn usb_attach_second_shot_taken_before_first_attempt_reports_loss_is_stale() {
    let usb = session("ios-usb:a", "iPhone", PhonePlatform::IosUsb, true);
    let mut phones = registry(&[&usb]);
    let id = &usb.info.id;
    let a = phones.attach(id, owner("s", "Codex", 1), None).unwrap();
    let b = phones.attach(id, owner("s", "Codex", 1), None).unwrap();
    // B has received its screenshot but is still decoding when A loses USB.
    let captured_at = 1;
    assert_eq!(
        phones.finish_usb_attach(id, a, 2, Some("lost")),
        Err(UsbAttachError::Keep("lost".into()))
    );
    assert!(phones.usb_needs_recheck(id, b, captured_at));
    // If no fresh response is available, the old shot must fail closed.
    assert_eq!(
        phones.finish_usb_attach(id, b, captured_at, None),
        Err(UsbAttachError::Disconnect("lost".into()))
    );
    assert!(phones.detach(id, false));
    assert!(!phones.get(id).unwrap().info.available);
}

#[test]
fn usb_attach_rechecks_a_stale_shot_using_the_status_response_order() {
    let usb = session("ios-usb:a", "iPhone", PhonePlatform::IosUsb, true);
    let id = &usb.info.id;
    for loss in [None, Some("still lost")] {
        let mut phones = registry(&[&usb]);
        let a = phones.attach(id, owner("s", "Codex", 1), None).unwrap();
        let b = phones.attach(id, owner("s", "Codex", 1), None).unwrap();
        let captured_at = 1;
        assert_eq!(
            phones.finish_usb_attach(id, a, 2, Some("lost")),
            Err(UsbAttachError::Keep("lost".into()))
        );
        assert!(phones.usb_needs_recheck(id, b, captured_at));
        let result = phones.finish_usb_attach(id, b, 3, loss);
        if let Some(reason) = loss {
            assert_eq!(result, Err(UsbAttachError::Disconnect(reason.into())));
        } else {
            assert_eq!(result, Ok(()));
        }
        assert_eq!(phones.get(id).unwrap().info.available, loss.is_none());
    }
}

#[test]
fn usb_attach_early_failure_keeps_a_pending_same_session_attempt_alive() {
    let usb = session("ios-usb:a", "iPhone", PhonePlatform::IosUsb, true);
    let mut phones = registry(&[&usb]);
    let id = &usb.info.id;
    let a = phones.attach(id, owner("s", "Codex", 1), None).unwrap();
    let b = phones.attach(id, owner("s", "Codex", 1), None).unwrap();
    assert_eq!(
        phones.finish_usb_attach(id, a, 1, Some("lost")),
        Err(UsbAttachError::Keep("lost".into()))
    );
    assert!(!phones.usb_needs_recheck(id, b, 2));
    phones.finish_usb_attach(id, b, 2, None).unwrap();
    let phone = phones.get(id).unwrap();
    assert!(phone.is_live() && phone.info.available);
    assert_eq!(phone.info.status_note, None);
}

#[test]
fn usb_attach_disconnects_only_after_both_attempts_fail_in_either_order() {
    let usb = session("ios-usb:a", "iPhone", PhonePlatform::IosUsb, true);
    let id = &usb.info.id;
    for reverse in [false, true] {
        let mut phones = registry(&[&usb]);
        let a = phones.attach(id, owner("s", "Codex", 1), None).unwrap();
        let b = phones.attach(id, owner("s", "Codex", 1), None).unwrap();
        let (first, last) = if reverse { (b, a) } else { (a, b) };
        assert_eq!(
            phones.finish_usb_attach(id, first, 1, Some("first")),
            Err(UsbAttachError::Keep("first".into()))
        );
        assert_eq!(
            phones.finish_usb_attach(id, last, 2, Some("last")),
            Err(UsbAttachError::Disconnect("last".into()))
        );
        assert!(phones.detach(id, false));
        assert!(!phones.get(id).unwrap().info.available);
    }
}

#[test]
fn usb_attach_rolls_back_only_the_new_owner_on_first_shot_disconnect() {
    let usb = session("ios-usb:a", "iPhone", PhonePlatform::IosUsb, true);
    let id = &usb.info.id;
    let mut phones = registry(&[&usb]);
    let handle = phones.handle(id);
    for reused in [false, true] {
        phones.sync(vec![usb.info.clone()]);
        let first = phones.attach(id, owner("s", "Codex", 1), None).unwrap();
        let attempt = if reused {
            phones.finish_usb_attach(id, first, 1, None).unwrap();
            phones.attach(id, owner("s", "Codex", 1), None).unwrap()
        } else {
            first
        };
        assert_eq!(attempt.reused(), reused);
        let reason = "USB connection lost";
        let failure = phones
            .finish_usb_attach(id, attempt, 2, Some(reason))
            .unwrap_err();
        if reused {
            assert_eq!(failure, UsbAttachError::Keep(reason.into()));
        } else {
            assert_eq!(failure, UsbAttachError::Disconnect(reason.into()));
            assert!(phones.detach(id, false));
        }
        let phone = phones.get(id).unwrap();
        assert!(!phone.info.available);
        assert_eq!(phone.info.status_note.as_deref(), Some(reason));
        assert_eq!(phone.owner.is_some(), reused);
        assert!(!phones.kept.contains(id));
        assert_eq!(phones.handle(id), handle);
    }
}

#[test]
fn usb_attach_ignores_a_stale_first_shot_and_honors_confirmed_loss() {
    let mut usb = session("ios-usb:a", "iPhone", PhonePlatform::IosUsb, true);
    let id = &usb.info.id;
    let mut phones = registry(&[&usb]);
    let old = phones.attach(id, owner("s", "Codex", 1), None).unwrap();
    phones.detach(id, false);
    let current = phones.attach(id, owner("s", "Codex", 1), None).unwrap();
    assert!(phones.finish_usb_attach(id, old, 1, Some("lost")).is_err());
    assert!(phones.get(id).unwrap().info.available);
    assert_eq!(phones.get(id).unwrap().attachment_id, current.generation);

    usb.info.available = false;
    usb.info.status_note = Some("Discovery timed out".into());
    phones.sync(vec![usb.info.clone()]);
    assert_eq!(
        phones.finish_usb_attach(id, current, 2, Some("USB connection lost")),
        Err(UsbAttachError::Disconnect("USB connection lost".into()))
    );
    assert_eq!(
        phones.get(id).unwrap().info.status_note.as_deref(),
        Some("USB connection lost")
    );
    assert!(phones.detach(id, false));
}

#[test]
fn usb_attach_success_cannot_revive_a_removed_phone() {
    let usb = session("ios-usb:a", "iPhone", PhonePlatform::IosUsb, true);
    let mut phones = registry(&[&usb]);
    let id = &usb.info.id;
    let attempt = phones.attach(id, owner("s", "Codex", 1), None).unwrap();
    phones.sync(vec![]);
    assert!(phones.finish_usb_attach(id, attempt, 1, None).is_err());
    assert!(phones.get(id).is_none());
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
