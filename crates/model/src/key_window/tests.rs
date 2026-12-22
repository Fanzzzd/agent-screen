use super::*;

const AGENT: AppWindow = AppWindow {
    id: 1,
    on_agent_display: true,
    on_other_display: false,
};
const OTHER_AGENT: AppWindow = AppWindow {
    id: 2,
    on_agent_display: true,
    on_other_display: false,
};
const USER: AppWindow = AppWindow {
    id: 3,
    on_agent_display: false,
    on_other_display: false,
};

#[test]
fn the_agents_window_focused_takes_the_keys() {
    assert_eq!(key_window(1, Some(1), &[AGENT, USER]), KeyWindow::Target);
}

#[test]
fn the_users_window_focused_refuses_them() {
    let reach = key_window(1, Some(3), &[AGENT, USER]);
    assert_eq!(reach, KeyWindow::Elsewhere(Some(3)));
    assert!(!reach.safe());
}

#[test]
fn a_focused_window_not_listed_may_be_the_users() {
    assert_eq!(
        key_window(1, Some(9), &[AGENT]),
        KeyWindow::Elsewhere(Some(9))
    );
}

#[test]
fn another_window_on_the_same_display_keeps_them_off_the_users_screens() {
    let reach = key_window(1, Some(2), &[AGENT, OTHER_AGENT, USER]);
    assert_eq!(reach, KeyWindow::AgentDisplay);
    assert!(reach.safe());
}

#[test]
fn unknown_focus_is_safe_only_with_no_window_elsewhere() {
    assert_eq!(
        key_window(1, None, &[AGENT, OTHER_AGENT]),
        KeyWindow::AgentDisplay
    );
    assert_eq!(
        key_window(1, None, &[AGENT, USER]),
        KeyWindow::Elsewhere(None)
    );
}

#[test]
fn remote_panel_subsheet_focused_on_same_agent_display_is_safe() {
    let host_windows = [
        AppWindow {
            id: 49295,
            on_agent_display: true,
            on_other_display: false,
        },
        AppWindow {
            id: 49301,
            on_agent_display: true,
            on_other_display: false,
        },
        USER,
    ];
    let remote_views = [
        RemoteWindow {
            remote_id: 8440,
            host_id: 49295,
            on_agent_display: true,
            on_other_display: false,
        },
        RemoteWindow {
            remote_id: 8441,
            host_id: 49301,
            on_agent_display: true,
            on_other_display: false,
        },
    ];
    let reach = remote_key_window(
        8440,
        49295,
        Some(8441),
        Some(49301),
        &host_windows,
        &remote_views,
    );
    assert_eq!(reach, KeyWindow::AgentDisplay);
    assert!(reach.safe());
}

#[test]
fn remote_panel_when_host_app_focuses_user_window_refuses() {
    let host_windows = [
        AppWindow {
            id: 49295,
            on_agent_display: true,
            on_other_display: false,
        },
        USER,
    ];
    let remote_views = [RemoteWindow {
        remote_id: 8440,
        host_id: 49295,
        on_agent_display: true,
        on_other_display: false,
    }];
    let reach = remote_key_window(
        8440,
        49295,
        Some(8440),
        Some(USER.id),
        &host_windows,
        &remote_views,
    );
    assert_eq!(reach, KeyWindow::Elsewhere(Some(USER.id)));
    assert!(!reach.safe());
}

#[test]
fn unlisted_focused_id_distinguished_from_unknown_focus() {
    assert_eq!(
        RefusedWindow::classify(Some(49301), None),
        RefusedWindow::Unlisted(49301)
    );
    assert_eq!(RefusedWindow::classify(None, None), RefusedWindow::Unknown);
    assert_eq!(
        RefusedWindow::classify(Some(10), Some("Notes")),
        RefusedWindow::Named("Notes".into())
    );
    assert_eq!(
        RefusedWindow::classify(Some(10), Some("")),
        RefusedWindow::Untitled(10)
    );
}

#[test]
fn remote_panel_edge_cases_fail_closed_for_other_session_unlisted_and_unknown() {
    let host_on_this = AppWindow {
        id: 49295,
        on_agent_display: true,
        on_other_display: false,
    };
    let host_on_other = AppWindow {
        id: 50000,
        on_agent_display: true,
        on_other_display: true,
    };
    let remote_on_this = RemoteWindow {
        remote_id: 8440,
        host_id: 49295,
        on_agent_display: true,
        on_other_display: false,
    };
    let remote_on_other = RemoteWindow {
        remote_id: 8442,
        host_id: 50000,
        on_agent_display: true,
        on_other_display: true,
    };

    assert_eq!(
        remote_key_window(
            8440,
            49295,
            Some(8442),
            None,
            &[host_on_this, host_on_other],
            &[remote_on_this, remote_on_other],
        ),
        KeyWindow::OtherSession(50000)
    );

    assert_eq!(
        remote_key_window(
            8440,
            49295,
            Some(99999),
            Some(49295),
            &[host_on_this, USER],
            &[remote_on_this],
        ),
        KeyWindow::Elsewhere(Some(99999))
    );

    assert_eq!(
        remote_key_window(
            8440,
            49295,
            None,
            None,
            &[host_on_this, USER],
            &[remote_on_this],
        ),
        KeyWindow::Elsewhere(None)
    );

    let sheet_on_this = AppWindow {
        id: 49301,
        on_agent_display: true,
        on_other_display: false,
    };
    assert_eq!(
        remote_key_window(
            8440,
            49295,
            None,
            Some(49301),
            &[host_on_this, sheet_on_this, USER],
            &[remote_on_this],
        ),
        KeyWindow::AgentDisplay
    );
}

#[test]
fn remote_panel_refuses_unknown_host_focus_when_user_window_exists() {
    let host_on_this = AppWindow {
        id: 49295,
        on_agent_display: true,
        on_other_display: false,
    };
    let sheet_on_this = AppWindow {
        id: 49301,
        on_agent_display: true,
        on_other_display: false,
    };
    let remote_on_this = RemoteWindow {
        remote_id: 8440,
        host_id: 49295,
        on_agent_display: true,
        on_other_display: false,
    };
    let subsheet_on_this = RemoteWindow {
        remote_id: 8441,
        host_id: 49301,
        on_agent_display: true,
        on_other_display: false,
    };

    let reach_target = remote_key_window(
        8440,
        49295,
        Some(8440),
        None,
        &[host_on_this, USER],
        &[remote_on_this],
    );
    assert_eq!(reach_target, KeyWindow::Elsewhere(None));
    assert!(!reach_target.safe());

    let reach_subsheet = remote_key_window(
        8440,
        49295,
        Some(8441),
        None,
        &[host_on_this, sheet_on_this, USER],
        &[remote_on_this, subsheet_on_this],
    );
    assert_eq!(reach_subsheet, KeyWindow::Elsewhere(None));
    assert!(!reach_subsheet.safe());

    assert_eq!(
        remote_key_window(8440, 49295, Some(8440), None, &[], &[remote_on_this]),
        KeyWindow::Elsewhere(None)
    );

    assert_eq!(
        remote_key_window(
            8440,
            49295,
            Some(8440),
            None,
            &[host_on_this],
            &[remote_on_this],
        ),
        KeyWindow::Target
    );
}

#[test]
fn remote_panel_refuses_missing_target_location() {
    let sheet_on_this = AppWindow {
        id: 49301,
        on_agent_display: true,
        on_other_display: false,
    };

    let reach_empty = remote_key_window(8440, 49295, Some(8440), Some(49295), &[], &[]);
    assert_eq!(reach_empty, KeyWindow::Elsewhere(Some(49295)));
    assert!(!reach_empty.safe());

    let reach_missing =
        remote_key_window(8440, 49295, Some(8440), Some(49301), &[sheet_on_this], &[]);
    assert_eq!(reach_missing, KeyWindow::Elsewhere(Some(49295)));
    assert!(!reach_missing.safe());
}

#[test]
fn background_gated_stream_stops_when_host_becomes_frontmost_before_worker_starts() {
    // Regression test for Astra R3 P1 (#696): keys_gate saw the host in the
    // background (`PostGate::Background`), then the host became frontmost
    // (with a user window + hosted panel on the Agent Display) before the
    // worker began delivering key 0. The worker must NOT self-promote to
    // frontmost; it must stop immediately on key 0 without trusting live
    // reachability so the caller re-gates through Accessibility / repeat refusal.
    let mut revalidated = false;
    assert!(!stream_key_allowed(PostGate::Background, true, || {
        revalidated = true;
        true
    }));
    assert!(!revalidated);

    // Remaining in the background allows posting without AX revalidation.
    assert!(stream_key_allowed(PostGate::Background, false, || {
        revalidated = true;
        false
    }));
    assert!(!revalidated);
}

#[test]
fn remote_front_stream_stops_when_user_window_appears_off_display() {
    let host_on_this = AppWindow {
        id: 49295,
        on_agent_display: true,
        on_other_display: false,
    };
    let sheet_on_this = AppWindow {
        id: 49301,
        on_agent_display: true,
        on_other_display: false,
    };

    // FrontStream (TargetFocused) stays safe only while every host window is on
    // Agent Displays; a user window appearing off-display forces re-gating.
    assert!(remote_stream_front_safe(
        PostGate::FrontStream,
        &[host_on_this, sheet_on_this],
        KeyWindow::AgentDisplay,
    ));
    assert!(!remote_stream_front_safe(
        PostGate::FrontStream,
        &[host_on_this, sheet_on_this, USER],
        KeyWindow::AgentDisplay,
    ));
    assert!(!remote_stream_front_safe(
        PostGate::FrontStream,
        &[],
        KeyWindow::AgentDisplay,
    ));

    // FrontDiscrete (AgentDisplayFocused, single key) permits an off-display
    // user window as long as live reachability stays on the Agent Display.
    assert!(remote_stream_front_safe(
        PostGate::FrontDiscrete,
        &[host_on_this, sheet_on_this, USER],
        KeyWindow::AgentDisplay,
    ));
    assert!(!remote_stream_front_safe(
        PostGate::FrontDiscrete,
        &[host_on_this, sheet_on_this, USER],
        KeyWindow::Elsewhere(Some(USER.id)),
    ));
}

#[test]
fn remote_stream_stays_open_on_agent_sheet_and_stops_on_user_window_switch() {
    let host_on_this = AppWindow {
        id: 49295,
        on_agent_display: true,
        on_other_display: false,
    };
    let sheet_on_this = AppWindow {
        id: 49301,
        on_agent_display: true,
        on_other_display: false,
    };
    let remote_on_this = RemoteWindow {
        remote_id: 8440,
        host_id: 49295,
        on_agent_display: true,
        on_other_display: false,
    };
    let subsheet_on_this = RemoteWindow {
        remote_id: 8441,
        host_id: 49301,
        on_agent_display: true,
        on_other_display: false,
    };
    let host_windows = [host_on_this, sheet_on_this, USER];
    let remote_views = [remote_on_this, subsheet_on_this];

    // Frontmost discrete key staying focused on Agent Display Go-to-Folder
    // sheet is allowed.
    let mut sent = 0;
    for _ in 0..4 {
        assert!(stream_key_allowed(PostGate::FrontDiscrete, true, || {
            remote_key_window(
                8440,
                49295,
                Some(8441),
                Some(49301),
                &host_windows,
                &remote_views,
            )
            .safe()
        }));
        sent += 1;
    }
    assert_eq!(sent, 4);

    // Frontmost host switching mid-stream to the user's window (or losing
    // readable host focus) stops immediately before the next key.
    let focus_sequence = [
        (Some(8441), Some(49301)),
        (Some(8441), Some(49301)),
        (Some(8441), Some(USER.id)),
        (Some(8441), Some(49301)),
    ];
    let mut sent_before_switch = 0;
    for (remote_f, host_f) in focus_sequence {
        if !stream_key_allowed(PostGate::FrontDiscrete, true, || {
            remote_key_window(8440, 49295, remote_f, host_f, &host_windows, &remote_views).safe()
        }) {
            break;
        }
        sent_before_switch += 1;
    }
    assert_eq!(sent_before_switch, 2);

    // Unreadable host focus while a user window exists stops immediately.
    assert!(!stream_key_allowed(PostGate::FrontDiscrete, true, || {
        remote_key_window(8440, 49295, Some(8441), None, &host_windows, &remote_views).safe()
    }));

    // Same-app frontmost discrete key also stops immediately if focus moved
    // to the user's window before posting.
    assert!(!stream_key_allowed(PostGate::FrontStream, true, || {
        key_window(AGENT.id, Some(USER.id), &[AGENT, USER]).safe()
    }));
}
