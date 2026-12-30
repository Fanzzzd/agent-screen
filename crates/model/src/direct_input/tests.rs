use super::*;

fn area() -> Rect {
    Rect::new(0.0, 0.0, 1440.0, 900.0)
}

#[test]
fn type_operation_token_is_bounded_and_hides_plaintext() {
    let secret = "s3cr3t-password-".repeat(200);
    let token = type_operation_token(1, &secret);
    assert!(token.len() < 64, "{token}");
    assert!(!token.contains("s3cr3t"));
    assert_eq!(token, type_operation_token(1, &secret));
    assert_ne!(token, type_operation_token(1, "other"));
    let reason = type_reason(&secret);
    assert!(!reason.contains("s3cr3t"));
    assert!(reason.contains(&secret.chars().count().to_string()));
}

#[test]
fn hold_duration_and_ime_validation_reject_invalid_inputs() {
    assert_eq!(validate_hold_duration_ms(1), Ok(1));
    assert_eq!(validate_hold_duration_ms(10_000), Ok(10_000));
    assert!(validate_hold_duration_ms(0).is_err());
    assert!(validate_hold_duration_ms(10_001).is_err());

    assert_eq!(reject_ime_flags(false, None), Ok(()));
    assert!(reject_ime_flags(true, None).is_err());
    assert!(reject_ime_flags(false, Some("com.apple.keylayout.ABC")).is_err());
}

#[test]
fn element_actions_classify_reads_vs_mutations_and_gate_protected_reads() {
    assert_eq!(
        classify_element_action("read_text"),
        Some(ElementOpKind::ReadOnly)
    );
    for op in [
        "press",
        "show_menu",
        "set_value",
        "insert_text",
        "focus",
        "increment",
        "decrement",
        "scroll_into_view",
    ] {
        assert_eq!(
            classify_element_action(op),
            Some(ElementOpKind::Mutating),
            "{op}"
        );
    }
    assert_eq!(classify_element_action("unknown"), None);
    for (action, button, count) in [
        ("click", crate::real_click::Button::Left, 1),
        ("double_click", crate::real_click::Button::Left, 2),
        ("right_click", crate::real_click::Button::Right, 1),
    ] {
        assert_eq!(
            classify_element_action(action),
            Some(ElementOpKind::Click(Click { button, count }))
        );
    }

    assert!(authorize_user_display_read(true, false).is_err());
    assert!(authorize_user_display_read(true, true).is_ok());
    assert!(authorize_user_display_read(false, false).is_ok());
}

fn host42() -> EndpointPids {
    EndpointPids::host_only(42)
}

fn base() -> LiveObservation {
    LiveObservation {
        area: area(),
        hit_pids: Some(host42()),
        hit_window: None,
        hit_protected: false,
        hit_self_ui: false,
        hit_unverified: false,
        to_hit_pids: Some(host42()),
        to_hit_protected: false,
        to_hit_self_ui: false,
        to_hit_unverified: false,
        front_pid: Some(42),
        front_protected: false,
        front_self_ui: false,
        focused_on_display: true,
        screen_locked: false,
        system_prompt: false,
        secure_input: false,
    }
}

fn pointer() -> TargetExpectation {
    TargetExpectation::Pointer {
        point: (100.0, 200.0),
        expect_pids: Some(host42()),
    }
}

fn drag() -> TargetExpectation {
    TargetExpectation::Drag {
        from: (10.0, 10.0),
        to: (200.0, 200.0),
        expect_pids: Some(host42()),
        expect_to_pids: Some(host42()),
    }
}

fn keyboard() -> TargetExpectation {
    TargetExpectation::Keyboard {
        expect_pid: Some(42),
    }
}

fn element() -> TargetExpectation {
    TargetExpectation::Element {
        expect_pid: 42,
        secure_field: false,
    }
}

fn passes(target: TargetExpectation, seen: &LiveObservation, unrestricted: bool) -> bool {
    let lift = Lift {
        unrestricted,
        user_allowed: false,
    };
    verify_execution(area(), target, seen, lift).is_ok()
}

#[test]
fn verify_execution_catches_pid_swap_and_protected_drift() {
    // Matching pointer passes; swapped PID fails.
    assert!(passes(pointer(), &base(), false));
    let swapped = LiveObservation {
        hit_pids: Some(EndpointPids::host_only(99)),
        ..base()
    };
    assert!(!passes(pointer(), &swapped, false));

    // Protected App blocks unless unrestricted.
    let prot = LiveObservation {
        hit_protected: true,
        ..base()
    };
    assert!(!passes(pointer(), &prot, false));
    assert!(passes(pointer(), &prot, true));
}

#[test]
fn verify_execution_always_refuses_self_ui_and_a_locked_screen() {
    for unrestricted in [false, true] {
        let self_hit = LiveObservation {
            hit_self_ui: true,
            ..base()
        };
        assert!(!passes(pointer(), &self_hit, unrestricted));
        let drag_to_self = LiveObservation {
            to_hit_self_ui: true,
            ..base()
        };
        assert!(!passes(drag(), &drag_to_self, unrestricted));
        let front_self = LiveObservation {
            front_self_ui: true,
            ..base()
        };
        assert!(!passes(keyboard(), &front_self, unrestricted));
        let locked = LiveObservation {
            screen_locked: true,
            ..base()
        };
        assert!(!passes(element(), &locked, unrestricted));
    }
}

#[test]
fn verify_execution_blocks_drag_prompts_and_secure_input_unless_unrestricted() {
    // Drag destination Protected App, system prompt, and Secure Input block when !unrestricted.
    let drag_to_prot = LiveObservation {
        to_hit_protected: true,
        ..base()
    };
    assert!(!passes(drag(), &drag_to_prot, false));
    assert!(passes(drag(), &drag_to_prot, true));

    let prompt = LiveObservation {
        system_prompt: true,
        ..base()
    };
    assert!(!passes(element(), &prompt, false));
    assert!(passes(element(), &prompt, true));

    let secure = LiveObservation {
        secure_input: true,
        ..base()
    };
    assert!(!passes(element(), &secure, false));
    assert!(passes(element(), &secure, true));
}

#[test]
fn verify_execution_blocks_unverified_targets_unless_unrestricted() {
    // Unverified targets (such as Window Server menu bar chrome) block
    // when !unrestricted and pass when unrestricted.
    let unverified = LiveObservation {
        hit_pids: None,
        hit_unverified: true,
        ..base()
    };
    let menu_bar = TargetExpectation::Pointer {
        point: (100.0, 10.0),
        expect_pids: None,
    };
    assert!(!passes(menu_bar, &unverified, false));
    assert!(passes(menu_bar, &unverified, true));
}

#[test]
fn verify_execution_fails_a_keyboard_on_another_screen_or_app() {
    // Keyboard fails when focused window is on another screen or app changed.
    let other_screen = LiveObservation {
        focused_on_display: false,
        ..base()
    };
    assert!(!passes(keyboard(), &other_screen, false));
    let other_app = LiveObservation {
        front_pid: Some(77),
        ..base()
    };
    assert!(!passes(keyboard(), &other_app, false));
}

const ALLOWED: Lift = Lift {
    unrestricted: false,
    user_allowed: true,
};

fn allowed_passes(target: TargetExpectation, seen: &LiveObservation) -> bool {
    verify_execution(area(), target, seen, ALLOWED).is_ok()
}

#[test]
fn the_users_allow_lifts_prompts_and_protected_apps() {
    // A prompt on screen, or a Protected App under the point: the
    // mode alone refuses; the user's Allow and No restrictions run it.
    for live in [
        LiveObservation {
            system_prompt: true,
            ..base()
        },
        LiveObservation {
            hit_protected: true,
            front_protected: true,
            ..base()
        },
    ] {
        assert!(!passes(pointer(), &live, false));
        assert!(allowed_passes(pointer(), &live));
        assert!(passes(pointer(), &live, true));
        assert!(allowed_passes(keyboard(), &live));
    }
}

#[test]
fn the_users_allow_keeps_checking_a_drag_destination() {
    let drag_to_protected = LiveObservation {
        to_hit_protected: true,
        ..base()
    };
    assert!(!passes(drag(), &drag_to_protected, false));
    assert!(allowed_passes(drag(), &drag_to_protected));
    // A replacement Protected App appearing at the drag destination MUST
    // be refused even when the user clicked Allow for the original drag.
    let drag_replacement_protected = LiveObservation {
        to_hit_pids: Some(EndpointPids::host_only(99)),
        to_hit_protected: true,
        ..base()
    };
    assert!(!allowed_passes(drag(), &drag_replacement_protected));
    // Keeping the same hosted protected PID while swapping the host window
    // to a different process MUST also be refused even with explicit Allow.
    let hosted_orig = Some(EndpointPids::new(42, Some(700)));
    let hosted_new_host = Some(EndpointPids::new(99, Some(700)));
    let hosted_drag = TargetExpectation::Drag {
        from: (10.0, 10.0),
        to: (200.0, 200.0),
        expect_pids: Some(host42()),
        expect_to_pids: hosted_orig,
    };
    let same_hosted_swapped_host = LiveObservation {
        to_hit_pids: hosted_new_host,
        to_hit_protected: true,
        ..base()
    };
    assert!(!allowed_passes(hosted_drag, &same_hosted_swapped_host));
    let same_hosted_same_host = LiveObservation {
        to_hit_pids: hosted_orig,
        to_hit_protected: true,
        ..base()
    };
    assert!(allowed_passes(hosted_drag, &same_hosted_same_host));
    let drag_unknown_dest = TargetExpectation::Drag {
        from: (10.0, 10.0),
        to: (200.0, 200.0),
        expect_pids: Some(host42()),
        expect_to_pids: None,
    };
    assert!(!allowed_passes(
        drag_unknown_dest,
        &drag_replacement_protected
    ));
}

#[test]
fn the_users_allow_lifts_neither_the_lock_nor_own_windows_nor_secrets() {
    // The Allow still checks the target, and lifts neither the lock,
    // Agent Screen's own windows, Secure Input, a password field nor
    // an unverified target.
    let swapped = LiveObservation {
        system_prompt: true,
        hit_pids: Some(EndpointPids::host_only(7)),
        ..base()
    };
    assert!(!allowed_passes(pointer(), &swapped));
    for live in [
        LiveObservation {
            screen_locked: true,
            ..base()
        },
        LiveObservation {
            hit_self_ui: true,
            ..base()
        },
        LiveObservation {
            secure_input: true,
            ..base()
        },
        LiveObservation {
            hit_unverified: true,
            ..base()
        },
    ] {
        assert!(!allowed_passes(pointer(), &live), "{live:?}");
    }
    let password = TargetExpectation::Element {
        expect_pid: 42,
        secure_field: true,
    };
    assert!(!allowed_passes(password, &base()));
    assert!(passes(password, &base(), true));
}

#[test]
fn password_fields_and_allow_needs() {
    assert!(is_secure_field(Some("AXSecureTextField"), None));
    assert!(is_secure_field(
        Some("AXTextField"),
        Some("AXSecureTextField")
    ));
    assert!(!is_secure_field(Some("AXTextField"), None));
    assert!(!is_secure_field(None, None));
    assert!(authorize_element(true, false).is_err());
    assert!(authorize_element(true, true).is_ok());
    assert!(authorize_element(false, false).is_ok());
    assert!(needs_user_allow(true, false, false));
    assert!(needs_user_allow(false, true, false));
    assert!(!needs_user_allow(false, false, false));
    assert!(!needs_user_allow(true, true, true));
}

#[test]
fn cursor_maps_inside_display_and_returns_none_outside() {
    assert_eq!(
        map_cursor_to_display((100.0, 200.0), Rect::new(50.0, 100.0, 800.0, 600.0), 2.0),
        Some((100.0, 200.0))
    );
    assert_eq!(
        map_cursor_to_display((10.0, 200.0), Rect::new(50.0, 100.0, 800.0, 600.0), 2.0),
        None
    );
}

#[test]
fn the_hash_is_fnv1a64() {
    // Published test vectors.
    assert_eq!(fnv1a64(b""), 0xcbf2_9ce4_8422_2325);
    assert_eq!(fnv1a64(b"a"), 0xaf63_dc4c_8601_ec8c);
}
