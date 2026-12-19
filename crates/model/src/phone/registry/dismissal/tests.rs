use super::*;
use crate::model::Owner;
use crate::phone::PhoneRoute;
use crate::phone::test_support::android_phone;

#[test]
fn dismiss_hides_phone_across_sync_detaches_agent_and_restores_cleanly() {
    let mut phones = Phones::default();
    let p1 = android_phone("p1", true);
    let p2 = android_phone("p2", true);
    let id1 = p1.id.clone();
    let id2 = p2.id.clone();
    phones.sync(vec![p1.clone(), p2.clone()]);
    let owner = Owner {
        session_key: "s1".into(),
        client: "Codex".into(),
        title: "T".into(),
        connection: 1,
    };
    phones.attach(&id1, owner.clone(), None).unwrap();
    phones.enqueue_request(
        id1.clone(),
        p1.name.clone(),
        p1.platform,
        true,
        owner,
        None,
        false,
        None,
    );

    let affected = phones.dismiss(&id1);
    assert_eq!(affected, vec![id1.clone()]);
    assert!(phones.is_dismissed(&id1));
    assert!(phones.get(&id1).unwrap().owner.is_none());
    assert!(phones.requests.is_empty());
    assert_eq!(phones.shown().len(), 1);
    assert_eq!(phones.shown()[0].info.id, id2);
    assert_eq!(phones.ordered().len(), 1);
    assert_eq!(phones.dismissed_shown().len(), 1);
    assert_eq!(phones.dismissed_shown()[0].info.id, id1);

    // Discovery sync does not re-show a dismissed phone.
    phones.sync(vec![p1.clone(), p2.clone()]);
    assert_eq!(phones.shown().len(), 1);
    assert_eq!(phones.dismissed_shown().len(), 1);

    // Unplugging keeps the dismissal persisted and counts as offline.
    phones.sync(vec![p2.clone()]);
    assert_eq!(phones.dismissed_shown().len(), 0);
    assert_eq!(phones.dismissed_offline_count(), 1);

    // JSON round-trip preserves dismissed IDs.
    let json = phones.dismissed_to_json().to_string();
    let loaded = Phones::dismissed_from_json(&json);
    assert_eq!(loaded, phones.dismissed);

    // Replugging and restoring brings it back immediately.
    phones.sync(vec![p1, p2]);
    assert!(phones.restore(&id1));
    assert!(!phones.is_dismissed(&id1));
    assert_eq!(phones.shown().len(), 2);
    assert_eq!(phones.dismissed_shown().len(), 0);
}

#[test]
fn dismiss_and_restore_cover_mirrored_and_usb_pair_together() {
    let mut phones = Phones::default();
    let usb = PhoneInfo {
        id: "ios-usb:udid-1".into(),
        platform: PhonePlatform::IosUsb,
        route: PhoneRoute::IosCoreDevice,
        name: "My iPhone".into(),
        serial: "udid-1".into(),
        os_version: Some("18.0".into()),
        screen_size: (1179, 2556),
        available: true,
        status_note: None,
        is_physical: true,
    };
    let mirroring = PhoneInfo {
        id: "ios-mirroring:1".into(),
        platform: PhonePlatform::IphoneMirroring,
        route: PhoneRoute::IphoneMirroring,
        name: "My iPhone".into(),
        serial: "1".into(),
        os_version: Some("18.0".into()),
        screen_size: (1179, 2556),
        available: true,
        status_note: None,
        is_physical: true,
    };
    phones.sync(vec![usb.clone(), mirroring.clone()]);
    assert_eq!(phones.shown().len(), 1);

    let affected = phones.dismiss(&usb.id);
    assert_eq!(affected.len(), 2);
    assert!(phones.is_dismissed(&usb.id));
    assert!(phones.is_dismissed(&mirroring.id));
    // Neither entry leaks back into Peek after dismissing one of the pair.
    assert!(phones.shown().is_empty());
    assert_eq!(phones.dismissed_shown().len(), 1);

    // Restoring either restores the pair together.
    assert!(phones.restore(&mirroring.id));
    assert!(!phones.is_dismissed(&usb.id));
    assert!(!phones.is_dismissed(&mirroring.id));
    assert_eq!(phones.shown().len(), 1);
}

#[test]
fn dismiss_propagates_to_later_usb_twin_blocks_attach_and_restore_offline_keeps_connected() {
    let mut phones = Phones::default();
    let mirroring = PhoneInfo {
        id: "ios-mirroring:1".into(),
        platform: PhonePlatform::IphoneMirroring,
        route: PhoneRoute::IphoneMirroring,
        name: "My iPhone".into(),
        serial: "1".into(),
        os_version: Some("18.0".into()),
        screen_size: (1179, 2556),
        available: true,
        status_note: None,
        is_physical: true,
    };
    let usb = PhoneInfo {
        id: "ios-usb:udid-1".into(),
        platform: PhonePlatform::IosUsb,
        route: PhoneRoute::IosCoreDevice,
        name: "My iPhone".into(),
        serial: "udid-1".into(),
        os_version: Some("18.0".into()),
        screen_size: (1179, 2556),
        available: true,
        status_note: None,
        is_physical: true,
    };
    let offline_android = android_phone("offline-1", true);

    // Dismiss over Mirroring while USB is absent, plus dismiss an offline Android.
    phones.sync(vec![mirroring.clone(), offline_android.clone()]);
    phones.dismiss(&mirroring.id);
    phones.dismiss(&offline_android.id);
    // Android unplugs while Mirroring stays connected and USB plugs in.
    phones.sync(vec![mirroring.clone(), usb.clone()]);

    // USB twin is automatically dismissed and cannot be attached or shown.
    assert!(phones.is_dismissed(&usb.id));
    assert!(phones.ordered().is_empty());
    assert!(phones.shown().is_empty());
    let owner = Owner {
        session_key: "s1".into(),
        client: "Codex".into(),
        title: "T".into(),
        connection: 1,
    };
    assert_eq!(
        phones.attach(&usb.id, owner, None),
        Err("phone has been removed".into())
    );

    // Restoring offline removed devices clears only the offline Android,
    // preserving the connected dismissed iPhone pair.
    assert_eq!(phones.dismissed_offline_count(), 1);
    assert_eq!(phones.restore_offline(), 1);
    assert_eq!(phones.dismissed_offline_count(), 0);
    assert!(!phones.is_dismissed(&offline_android.id));
    assert!(phones.is_dismissed(&mirroring.id));
    assert!(phones.is_dismissed(&usb.id));
}

#[test]
fn closed_mirroring_placeholder_dismissal_never_hides_unrelated_usb_iphone() {
    let mut phones = Phones::default();
    let placeholder = PhoneInfo {
        id: "iphone-mirroring:default".into(),
        platform: PhonePlatform::IphoneMirroring,
        route: PhoneRoute::IphoneMirroring,
        name: "iPhone Mirroring".into(),
        serial: "com.apple.ScreenContinuity".into(),
        os_version: None,
        screen_size: (390, 844),
        available: false,
        status_note: Some("Open iPhone Mirroring".into()),
        is_physical: true,
    };
    let usb = PhoneInfo {
        id: "ios-usb:udid-other".into(),
        platform: PhonePlatform::IosUsb,
        route: PhoneRoute::IosCoreDevice,
        name: "Work iPhone".into(),
        serial: "udid-other".into(),
        os_version: Some("18.0".into()),
        screen_size: (1179, 2556),
        available: true,
        status_note: None,
        is_physical: true,
    };
    phones.sync(vec![placeholder.clone()]);
    phones.dismiss(&placeholder.id);
    // Plugging in a USB iPhone while Mirroring stays closed OR reopens
    // unnamed ("iPhone Mirroring") must keep the USB iPhone visible.
    phones.sync(vec![placeholder.clone(), usb.clone()]);
    assert!(phones.is_dismissed(&placeholder.id));
    assert!(!phones.is_dismissed(&usb.id));
    assert_eq!(phones.shown().len(), 1);
    assert_eq!(phones.shown()[0].info.id, usb.id);

    let mut unnamed_open = placeholder.clone();
    unnamed_open.available = true;
    unnamed_open.status_note = None;
    phones.sync(vec![unnamed_open, usb.clone()]);
    assert!(phones.is_dismissed(&placeholder.id));
    assert!(!phones.is_dismissed(&usb.id));
    assert_eq!(phones.shown().len(), 1);
    assert_eq!(phones.shown()[0].info.id, usb.id);
}

#[test]
#[expect(
    clippy::too_many_lines,
    clippy::cognitive_complexity,
    reason = "one scenario walks the whole restore sequence across restarts"
)]
fn restoring_usb_while_mirroring_closed_is_not_rehidden_when_mirroring_reopens() {
    let mut phones = Phones::default();
    let mirroring_open = PhoneInfo {
        id: "iphone-mirroring:default".into(),
        platform: PhonePlatform::IphoneMirroring,
        route: PhoneRoute::IphoneMirroring,
        name: "iPhone Mirroring (My iPhone)".into(),
        serial: "com.apple.ScreenContinuity".into(),
        os_version: None,
        screen_size: (390, 844),
        available: true,
        status_note: None,
        is_physical: true,
    };
    let mirroring_closed = PhoneInfo {
        name: "iPhone Mirroring".into(),
        available: false,
        status_note: Some("Open iPhone Mirroring".into()),
        ..mirroring_open.clone()
    };
    let usb = PhoneInfo {
        id: "ios-usb:udid-1".into(),
        platform: PhonePlatform::IosUsb,
        route: PhoneRoute::IosCoreDevice,
        name: "My iPhone".into(),
        serial: "udid-1".into(),
        os_version: Some("18.0".into()),
        screen_size: (1179, 2556),
        available: true,
        status_note: None,
        is_physical: true,
    };

    // Dismiss the active named pair, reload from JSON before restoring (so
    // persisted name maps are exercised end-to-end), close Mirroring, then
    // restore USB and restart again.
    phones.sync(vec![mirroring_open.clone(), usb.clone()]);
    phones.dismiss(&usb.id);
    assert!(phones.is_dismissed(&usb.id));
    assert!(phones.is_dismissed(&mirroring_open.id));

    let saved_dismissed = phones.dismissed_to_json().to_string();
    let mut reloaded_before_restore = Phones::default();
    reloaded_before_restore.load_dismissed_json(&saved_dismissed);
    reloaded_before_restore.sync(vec![mirroring_closed.clone(), usb.clone()]);
    assert!(reloaded_before_restore.restore(&usb.id));
    assert!(!reloaded_before_restore.is_dismissed(&usb.id));
    assert!(!reloaded_before_restore.is_dismissed(&mirroring_open.id));
    assert_eq!(reloaded_before_restore.shown().len(), 1);

    let saved_after_restore = reloaded_before_restore.dismissed_to_json().to_string();
    let mut restarted_after_restore = Phones::default();
    restarted_after_restore.load_dismissed_json(&saved_after_restore);
    restarted_after_restore.sync(vec![mirroring_open.clone(), usb.clone()]);
    assert!(!restarted_after_restore.is_dismissed(&usb.id));
    assert!(!restarted_after_restore.is_dismissed(&mirroring_open.id));
    assert_eq!(restarted_after_restore.shown().len(), 1);

    // Legacy array JSON (both IDs without saved names): even if USB is
    // backfilled first while Mirroring is closed and saved across a restart,
    // Mirroring keeps its pending legacy backfill marker so opening
    // Mirroring later backfills its name and closing + restoring USB clears
    // both transports cleanly.
    let mut legacy = Phones::default();
    legacy.load_dismissed_json(&serde_json::json!([mirroring_open.id, usb.id]).to_string());
    legacy.sync(vec![mirroring_closed.clone(), usb.clone()]);
    let legacy_partial = legacy.dismissed_to_json().to_string();
    let mut legacy_mid = Phones::default();
    legacy_mid.load_dismissed_json(&legacy_partial);
    legacy_mid.sync(vec![mirroring_open.clone(), usb.clone()]);
    legacy_mid.sync(vec![mirroring_closed.clone(), usb.clone()]);
    assert!(legacy_mid.restore(&usb.id));
    assert!(!legacy_mid.is_dismissed(&mirroring_open.id));
    let legacy_saved = legacy_mid.dismissed_to_json().to_string();
    let mut legacy_restarted = Phones::default();
    legacy_restarted.load_dismissed_json(&legacy_saved);
    legacy_restarted.sync(vec![mirroring_open.clone(), usb.clone()]);
    assert!(!legacy_restarted.is_dismissed(&usb.id));
    assert!(!legacy_restarted.is_dismissed(&mirroring_open.id));
    assert_eq!(legacy_restarted.shown().len(), 1);

    // Two USB iPhones sharing the same name with Mirroring closed: restoring
    // one USB iPhone must NOT clear a saved Mirroring dismissal (ambiguous).
    // Even if the second USB iPhone later disconnects and Mirroring reopens
    // (across a restart), the explicit USB restore must NOT be undone, and
    // Mirroring remains separately restorable in Add Device.
    let mut dup_usb = usb.clone();
    dup_usb.id = "ios-usb:udid-2".into();
    dup_usb.serial = "udid-2".into();
    let mut ambiguous = Phones::default();
    ambiguous.sync(vec![mirroring_open.clone()]);
    ambiguous.dismiss(&mirroring_open.id);
    ambiguous.sync(vec![mirroring_closed.clone(), usb.clone(), dup_usb.clone()]);
    ambiguous.dismiss(&usb.id);
    // While both usb and mirroring are dismissed and dup_usb is visible,
    // Add Device must list both usb and mirroring separately (never hide
    // mirroring by deduplicating only the dismissed subset).
    ambiguous.sync(vec![mirroring_open.clone(), usb.clone(), dup_usb.clone()]);
    let shown_dismissed_ids: Vec<&str> = ambiguous
        .dismissed_shown()
        .iter()
        .map(|p| p.info.id.as_str())
        .collect();
    assert!(shown_dismissed_ids.contains(&usb.id.as_str()));
    assert!(shown_dismissed_ids.contains(&mirroring_open.id.as_str()));
    ambiguous.sync(vec![mirroring_closed, usb.clone(), dup_usb.clone()]);
    assert!(ambiguous.restore(&usb.id));
    assert!(ambiguous.is_dismissed(&mirroring_open.id));
    let amb_saved = ambiguous.dismissed_to_json().to_string();
    let mut amb_restarted = Phones::default();
    amb_restarted.load_dismissed_json(&amb_saved);
    amb_restarted.sync(vec![mirroring_open.clone(), usb.clone()]);
    assert!(!amb_restarted.is_dismissed(&usb.id));
    assert!(amb_restarted.is_dismissed(&mirroring_open.id));
    assert_eq!(amb_restarted.shown().len(), 1);
    assert_eq!(amb_restarted.shown()[0].info.id, usb.id);
    assert_eq!(amb_restarted.dismissed_shown().len(), 1);
    assert_eq!(
        amb_restarted.dismissed_shown()[0].info.id,
        mirroring_open.id
    );

    // If Mirroring is dismissed AFTER usb was restored (while usb is
    // unplugged), reconnecting usb later DOES propagate the newer dismissal.
    let mut newer_dismiss = Phones::default();
    newer_dismiss.sync(vec![usb.clone()]);
    newer_dismiss.dismiss(&usb.id);
    assert!(newer_dismiss.restore(&usb.id));
    newer_dismiss.sync(vec![mirroring_open.clone()]);
    newer_dismiss.dismiss(&mirroring_open.id);
    newer_dismiss.sync(vec![mirroring_open.clone(), usb.clone()]);
    assert!(newer_dismiss.is_dismissed(&usb.id));

    // Reverse ambiguity: one offline dismissed USB phone plus two connected
    // same-name USB phones. Restoring Mirroring must NOT clear the offline
    // USB dismissal.
    let mut dup_usb_3 = usb.clone();
    dup_usb_3.id = "ios-usb:udid-3".into();
    dup_usb_3.serial = "udid-3".into();
    let mut rev_amb = Phones::default();
    rev_amb.sync(vec![usb.clone()]);
    rev_amb.dismiss(&usb.id);
    rev_amb.sync(vec![mirroring_open.clone(), dup_usb, dup_usb_3]);
    rev_amb.dismiss(&mirroring_open.id);
    assert!(rev_amb.restore(&mirroring_open.id));
    assert!(rev_amb.is_dismissed(&usb.id));
    assert!(!rev_amb.is_dismissed(&mirroring_open.id));
    // If the extra connected USB phones unplug and the offline dismissed
    // USB phone reconnects, the explicitly restored Mirroring stays visible.
    rev_amb.sync(vec![mirroring_open.clone(), usb.clone()]);
    assert!(!rev_amb.is_dismissed(&mirroring_open.id));
    assert!(rev_amb.is_dismissed(&usb.id));

    // Switching iPhone Mirroring between two distinct iPhones (same shared
    // Mirroring ID): restoring Mirroring while it shows iPhone A must NOT
    // suppress dismissal propagation when Mirroring later shows dismissed
    // USB iPhone B, and dismissing Mirroring for iPhone A must NOT hide B.
    let mirroring_a = PhoneInfo {
        name: "iPhone Mirroring (Phone A)".into(),
        ..mirroring_open.clone()
    };
    let mirroring_b = PhoneInfo {
        name: "iPhone Mirroring (Phone B)".into(),
        ..mirroring_open.clone()
    };
    let usb_b = PhoneInfo {
        id: "ios-usb:udid-b".into(),
        name: "Phone B".into(),
        serial: "udid-b".into(),
        ..usb.clone()
    };
    let mut switched = Phones::default();
    switched.sync(vec![usb_b.clone()]);
    switched.dismiss(&usb_b.id);
    switched.sync(vec![mirroring_a.clone()]);
    switched.dismiss(&mirroring_a.id);
    assert!(switched.restore(&mirroring_a.id));
    let switched_saved = switched.dismissed_to_json().to_string();
    let mut switched_reloaded = Phones::default();
    switched_reloaded.load_dismissed_json(&switched_saved);
    switched_reloaded.sync(vec![mirroring_b.clone(), usb_b.clone()]);
    assert!(switched_reloaded.is_dismissed(&usb_b.id));
    assert!(switched_reloaded.is_dismissed(&mirroring_b.id));
    assert!(switched_reloaded.shown().is_empty());

    // Dismissing Mirroring while it shows Phone A must not later dismiss
    // unrelated USB Phone B if Mirroring switches to Phone B.
    let mut cross_hide = Phones::default();
    cross_hide.sync(vec![mirroring_a.clone()]);
    cross_hide.dismiss(&mirroring_open.id);
    cross_hide.sync(vec![mirroring_b.clone(), usb_b.clone()]);
    assert!(!cross_hide.is_dismissed(&usb_b.id));
    assert_eq!(cross_hide.shown().len(), 1);
    assert_eq!(cross_hide.shown()[0].info.id, usb_b.id);

    // Restoring USB A while Mirroring currently displays Phone B (and USB B
    // is unplugged) must record a Mirroring restore only for Phone A, never
    // for Phone B — so reconnecting USB B (even across restart) still hides
    // Mirroring B.
    let usb_a = PhoneInfo {
        id: "ios-usb:udid-a".into(),
        name: "Phone A".into(),
        serial: "udid-a".into(),
        ..usb.clone()
    };
    let mut live_b_restore = Phones::default();
    live_b_restore.sync(vec![mirroring_a, usb_a.clone()]);
    live_b_restore.dismiss(&usb_a.id);
    live_b_restore.sync(vec![usb_b.clone()]);
    live_b_restore.dismiss(&usb_b.id);
    live_b_restore.sync(vec![mirroring_b.clone(), usb_a.clone()]);
    assert!(live_b_restore.restore(&usb_a.id));
    let saved_live_b = live_b_restore.dismissed_to_json().to_string();
    let mut restarted_live_b = Phones::default();
    restarted_live_b.load_dismissed_json(&saved_live_b);
    restarted_live_b.sync(vec![mirroring_b.clone(), usb_b.clone()]);
    assert!(restarted_live_b.is_dismissed(&usb_b.id));
    assert!(restarted_live_b.is_dismissed(&mirroring_b.id));
    assert!(restarted_live_b.shown().is_empty());

    // Dismissing an open Mirroring window with a generic placeholder title
    // ("iPhone Mirroring") must NOT backfill a name later and hide USB B
    // once Mirroring starts reporting Phone B's title.
    let mirroring_generic_open = PhoneInfo {
        name: "iPhone Mirroring".into(),
        available: true,
        status_note: None,
        ..mirroring_open.clone()
    };
    let mut generic_open = Phones::default();
    generic_open.sync(vec![mirroring_generic_open]);
    generic_open.dismiss(&mirroring_open.id);
    generic_open.sync(vec![mirroring_b, usb_b.clone()]);
    assert!(generic_open.is_dismissed(&mirroring_open.id));
    assert!(!generic_open.is_dismissed(&usb_b.id));
    assert_eq!(generic_open.shown().len(), 1);
    assert_eq!(generic_open.shown()[0].info.id, usb_b.id);

    // By contrast, a genuine persisted Mirroring dismissal (made while USB
    // was unplugged) MUST stay dismissed across restart when the first scan
    // sees both transports together.
    let mut dismissed_mirroring_only = Phones::default();
    dismissed_mirroring_only.sync(vec![mirroring_open.clone()]);
    dismissed_mirroring_only.dismiss(&mirroring_open.id);
    let saved_genuine = dismissed_mirroring_only.dismissed_to_json().to_string();
    let mut restarted_genuine = Phones::default();
    restarted_genuine.load_dismissed_json(&saved_genuine);
    restarted_genuine.sync(vec![mirroring_open.clone(), usb.clone()]);
    assert!(restarted_genuine.is_dismissed(&mirroring_open.id));
    assert!(restarted_genuine.is_dismissed(&usb.id));
    assert!(restarted_genuine.shown().is_empty());

    // Symmetric case with reload between dismiss and restore: dismissing
    // the active pair, reloading, unplugging USB, restoring Mirroring, and
    // restarting keeps both transports visible.
    let mut symmetric = Phones::default();
    symmetric.sync(vec![mirroring_open.clone(), usb.clone()]);
    symmetric.dismiss(&mirroring_open.id);
    let sym_dismissed = symmetric.dismissed_to_json().to_string();
    let mut sym_reloaded = Phones::default();
    sym_reloaded.load_dismissed_json(&sym_dismissed);
    sym_reloaded.sync(vec![mirroring_open.clone()]);
    assert!(sym_reloaded.restore(&mirroring_open.id));
    let saved_sym = sym_reloaded.dismissed_to_json().to_string();
    let mut restarted_sym = Phones::default();
    restarted_sym.load_dismissed_json(&saved_sym);
    restarted_sym.sync(vec![mirroring_open.clone(), usb.clone()]);
    assert!(!restarted_sym.is_dismissed(&mirroring_open.id));
    assert!(!restarted_sym.is_dismissed(&usb.id));
    assert_eq!(restarted_sym.shown().len(), 1);

    // A same-named USB iPad (`iPadOS`) must never be paired or hidden with
    // an iPhone Mirroring dismissal.
    let mut with_ipad = Phones::default();
    let ipad = PhoneInfo {
        id: "ios-usb:ipad-1".into(),
        platform: PhonePlatform::IosUsb,
        route: PhoneRoute::IosCoreDevice,
        name: "My iPhone".into(),
        serial: "ipad-1".into(),
        os_version: Some("iPadOS 18.0".into()),
        screen_size: (1668, 2388),
        available: true,
        status_note: None,
        is_physical: true,
    };
    with_ipad.sync(vec![mirroring_open.clone()]);
    with_ipad.dismiss(&mirroring_open.id);
    with_ipad.sync(vec![mirroring_open, ipad.clone()]);
    assert!(!with_ipad.is_dismissed(&ipad.id));
    assert_eq!(with_ipad.shown().len(), 1);
    assert_eq!(with_ipad.shown()[0].info.id, ipad.id);
}
