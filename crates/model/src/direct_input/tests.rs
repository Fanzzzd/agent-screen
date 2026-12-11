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

    assert!(authorize_user_display_read(true, false).is_err());
    assert!(authorize_user_display_read(true, true).is_ok());
    assert!(authorize_user_display_read(false, false).is_ok());
}

#[test]
fn verify_execution_catches_pid_swap_protected_drift_self_ui_and_system_guards() {
    let p42 = Some(EndpointPids::host_only(42));
    let base = LiveObservation {
        area: area(),
        hit_pids: p42,
        hit_protected: false,
        hit_self_ui: false,
        hit_unverified: false,
        to_hit_pids: p42,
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
    };

    // Matching pointer passes; swapped PID fails.
    assert!(
        verify_execution(
            area(),
            TargetExpectation::Pointer {
                point: (100.0, 200.0),
                expect_pids: p42,
            },
            &base,
            Lift::setting(false),
        )
        .is_ok()
    );
    let swapped = LiveObservation {
        hit_pids: Some(EndpointPids::host_only(99)),
        ..base
    };
    assert!(
        verify_execution(
            area(),
            TargetExpectation::Pointer {
                point: (100.0, 200.0),
                expect_pids: p42,
            },
            &swapped,
            Lift::setting(false),
        )
        .is_err()
    );

    // Protected App blocks unless unrestricted.
    let prot = LiveObservation {
        hit_protected: true,
        ..base
    };
    assert!(
        verify_execution(
            area(),
            TargetExpectation::Pointer {
                point: (100.0, 200.0),
                expect_pids: p42,
            },
            &prot,
            Lift::setting(false),
        )
        .is_err()
    );
    assert!(
        verify_execution(
            area(),
            TargetExpectation::Pointer {
                point: (100.0, 200.0),
                expect_pids: p42,
            },
            &prot,
            Lift::setting(true),
        )
        .is_ok()
    );

    // Self-UI and locked screen are ALWAYS refused even with unrestricted.
    for unrestricted in [false, true] {
        let self_hit = LiveObservation {
            hit_self_ui: true,
            ..base
        };
        assert!(
            verify_execution(
                area(),
                TargetExpectation::Pointer {
                    point: (100.0, 200.0),
                    expect_pids: p42,
                },
                &self_hit,
                Lift::setting(unrestricted),
            )
            .is_err()
        );
        let drag_to_self = LiveObservation {
            to_hit_self_ui: true,
            ..base
        };
        assert!(
            verify_execution(
                area(),
                TargetExpectation::Drag {
                    from: (10.0, 10.0),
                    to: (200.0, 200.0),
                    expect_pids: p42,
                    expect_to_pids: p42,
                },
                &drag_to_self,
                Lift::setting(unrestricted),
            )
            .is_err()
        );
        let front_self = LiveObservation {
            front_self_ui: true,
            ..base
        };
        assert!(
            verify_execution(
                area(),
                TargetExpectation::Keyboard {
                    expect_pid: Some(42),
                },
                &front_self,
                Lift::setting(unrestricted),
            )
            .is_err()
        );
        let locked = LiveObservation {
            screen_locked: true,
            ..base
        };
        assert!(
            verify_execution(
                area(),
                TargetExpectation::Element {
                    expect_pid: 42,
                    secure_field: false,
                },
                &locked,
                Lift::setting(unrestricted),
            )
            .is_err()
        );
    }

    // Drag destination Protected App, system prompt, and Secure Input block when !unrestricted.
    let drag_to_prot = LiveObservation {
        to_hit_protected: true,
        ..base
    };
    assert!(
        verify_execution(
            area(),
            TargetExpectation::Drag {
                from: (10.0, 10.0),
                to: (200.0, 200.0),
                expect_pids: p42,
                expect_to_pids: p42,
            },
            &drag_to_prot,
            Lift::setting(false),
        )
        .is_err()
    );
    assert!(
        verify_execution(
            area(),
            TargetExpectation::Drag {
                from: (10.0, 10.0),
                to: (200.0, 200.0),
                expect_pids: p42,
                expect_to_pids: p42,
            },
            &drag_to_prot,
            Lift::setting(true),
        )
        .is_ok()
    );

    let prompt = LiveObservation {
        system_prompt: true,
        ..base
    };
    assert!(
        verify_execution(
            area(),
            TargetExpectation::Element {
                expect_pid: 42,
                secure_field: false,
            },
            &prompt,
            Lift::setting(false),
        )
        .is_err()
    );
    assert!(
        verify_execution(
            area(),
            TargetExpectation::Element {
                expect_pid: 42,
                secure_field: false,
            },
            &prompt,
            Lift::setting(true),
        )
        .is_ok()
    );

    let secure = LiveObservation {
        secure_input: true,
        ..base
    };
    assert!(
        verify_execution(
            area(),
            TargetExpectation::Element {
                expect_pid: 42,
                secure_field: false,
            },
            &secure,
            Lift::setting(false),
        )
        .is_err()
    );
    assert!(
        verify_execution(
            area(),
            TargetExpectation::Element {
                expect_pid: 42,
                secure_field: false,
            },
            &secure,
            Lift::setting(true),
        )
        .is_ok()
    );

    // Unverified targets (such as Window Server menu bar chrome) block
    // when !unrestricted and pass when unrestricted.
    let unverified = LiveObservation {
        hit_pids: None,
        hit_unverified: true,
        ..base
    };
    assert!(
        verify_execution(
            area(),
            TargetExpectation::Pointer {
                point: (100.0, 10.0),
                expect_pids: None,
            },
            &unverified,
            Lift::setting(false),
        )
        .is_err()
    );
    assert!(
        verify_execution(
            area(),
            TargetExpectation::Pointer {
                point: (100.0, 10.0),
                expect_pids: None,
            },
            &unverified,
            Lift::setting(true),
        )
        .is_ok()
    );

    // Keyboard fails when focused window is on another screen or app changed.
    let other_screen = LiveObservation {
        focused_on_display: false,
        ..base
    };
    assert!(
        verify_execution(
            area(),
            TargetExpectation::Keyboard {
                expect_pid: Some(42),
            },
            &other_screen,
            Lift::setting(false),
        )
        .is_err()
    );
    let other_app = LiveObservation {
        front_pid: Some(77),
        ..base
    };
    assert!(
        verify_execution(
            area(),
            TargetExpectation::Keyboard {
                expect_pid: Some(42),
            },
            &other_app,
            Lift::setting(false),
        )
        .is_err()
    );
}

#[test]
fn the_users_allow_lifts_protected_apps_and_prompts_only() {
    let p42 = Some(EndpointPids::host_only(42));
    let base = LiveObservation {
        area: area(),
        hit_pids: p42,
        hit_protected: false,
        hit_self_ui: false,
        hit_unverified: false,
        to_hit_pids: p42,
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
    };
    let allowed = Lift {
        unrestricted: false,
        user_allowed: true,
    };
    let click = TargetExpectation::Pointer {
        point: (100.0, 200.0),
        expect_pids: p42,
    };
    let keys = TargetExpectation::Keyboard {
        expect_pid: Some(42),
    };
    // A prompt on screen, or a Protected App under the point: the
    // mode alone refuses; the user's Allow and No restrictions run it.
    for live in [
        LiveObservation {
            system_prompt: true,
            ..base
        },
        LiveObservation {
            hit_protected: true,
            front_protected: true,
            ..base
        },
    ] {
        assert!(verify_execution(area(), click, &live, Lift::setting(false)).is_err());
        assert!(verify_execution(area(), click, &live, allowed).is_ok());
        assert!(verify_execution(area(), click, &live, Lift::setting(true)).is_ok());
        assert!(verify_execution(area(), keys, &live, allowed).is_ok());
    }
    let drag = TargetExpectation::Drag {
        from: (10.0, 10.0),
        to: (200.0, 200.0),
        expect_pids: p42,
        expect_to_pids: p42,
    };
    let drag_to_protected = LiveObservation {
        to_hit_protected: true,
        ..base
    };
    assert!(verify_execution(area(), drag, &drag_to_protected, Lift::setting(false)).is_err());
    assert!(verify_execution(area(), drag, &drag_to_protected, allowed).is_ok());
    // A replacement Protected App appearing at the drag destination MUST
    // be refused even when the user clicked Allow for the original drag.
    let drag_replacement_protected = LiveObservation {
        to_hit_pids: Some(EndpointPids::host_only(99)),
        to_hit_protected: true,
        ..base
    };
    assert!(verify_execution(area(), drag, &drag_replacement_protected, allowed).is_err());
    // Keeping the same hosted protected PID while swapping the host window
    // to a different process MUST also be refused even with explicit Allow.
    let hosted_orig = Some(EndpointPids::new(42, Some(700)));
    let hosted_new_host = Some(EndpointPids::new(99, Some(700)));
    let hosted_drag = TargetExpectation::Drag {
        from: (10.0, 10.0),
        to: (200.0, 200.0),
        expect_pids: p42,
        expect_to_pids: hosted_orig,
    };
    let same_hosted_swapped_host = LiveObservation {
        to_hit_pids: hosted_new_host,
        to_hit_protected: true,
        ..base
    };
    assert!(verify_execution(area(), hosted_drag, &same_hosted_swapped_host, allowed).is_err());
    let same_hosted_same_host = LiveObservation {
        to_hit_pids: hosted_orig,
        to_hit_protected: true,
        ..base
    };
    assert!(verify_execution(area(), hosted_drag, &same_hosted_same_host, allowed).is_ok());
    let drag_unknown_dest = TargetExpectation::Drag {
        from: (10.0, 10.0),
        to: (200.0, 200.0),
        expect_pids: p42,
        expect_to_pids: None,
    };
    assert!(
        verify_execution(
            area(),
            drag_unknown_dest,
            &drag_replacement_protected,
            allowed
        )
        .is_err()
    );
    // The Allow still checks the target, and lifts neither the lock,
    // Agent Screen's own windows, Secure Input, a password field nor
    // an unverified target.
    let swapped = LiveObservation {
        system_prompt: true,
        hit_pids: Some(EndpointPids::host_only(7)),
        ..base
    };
    assert!(verify_execution(area(), click, &swapped, allowed).is_err());
    for live in [
        LiveObservation {
            screen_locked: true,
            ..base
        },
        LiveObservation {
            hit_self_ui: true,
            ..base
        },
        LiveObservation {
            secure_input: true,
            ..base
        },
        LiveObservation {
            hit_unverified: true,
            ..base
        },
    ] {
        assert!(
            verify_execution(area(), click, &live, allowed).is_err(),
            "{live:?}"
        );
    }
    let password = TargetExpectation::Element {
        expect_pid: 42,
        secure_field: true,
    };
    assert!(verify_execution(area(), password, &base, allowed).is_err());
    assert!(verify_execution(area(), password, &base, Lift::setting(true)).is_ok());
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
