use super::*;

fn no_window(id: i64, sighting: &WindowSighting) -> String {
    no_window_named(id, sighting, None)
}

#[test]
fn the_users_window_goes_above_one_sent_home_over_it() {
    assert!(user_window_below(&[2, 1], 2, 1));
    assert!(!user_window_below(&[1, 2], 2, 1));
    assert!(!user_window_below(&[2], 2, 1));
    assert!(!user_window_below(&[1], 2, 1));
}

#[test]
fn the_system_window_note_names_the_window_and_request_help() {
    let note = system_window_note(5, "Problem Reporter");
    assert!(note.contains("request_help") && note.contains("Window 5"));
}

#[test]
fn only_a_window_named_by_id_on_the_display_takes_just_a_frame() {
    assert_eq!(frame_in_place(Some(123), [456, 123]), Some(123));
    assert_eq!(frame_in_place(Some(123), [456]), None);
    assert_eq!(frame_in_place(None, [123]), None);
}

#[test]
fn a_placed_window_rises_above_its_own_apps_windows_on_the_display() {
    // The main window 1 in front of the child 2, both of pid 7; another
    // app's window 9 in front of both.
    let order = [(9, 8), (1, 7), (2, 7)];
    assert_eq!(raise_step(&order, 2, 7, Some(9)), RaiseStep::Raise);
    assert_eq!(raise_step(&order, 2, 7, Some(8)), RaiseStep::Raise);
    // In front of its app's windows already: another app's window
    // above it is not its sibling.
    assert_eq!(raise_step(&order, 1, 7, None), RaiseStep::Front);
    // Not on the display: on the user's screen, never raised.
    assert_eq!(raise_step(&order, 3, 7, None), RaiseStep::NotOnDisplay);
    assert_eq!(raise_step(&[], 3, 7, None), RaiseStep::NotOnDisplay);
    // The user is in that app: their key window stays theirs.
    assert_eq!(raise_step(&order, 2, 7, Some(7)), RaiseStep::UserFront);
    // Alone on the display.
    assert_eq!(raise_step(&[(2, 7)], 2, 7, Some(7)), RaiseStep::Front);
    // The front app can't be read: fail closed.
    assert_eq!(raise_step(&order, 2, 7, None), RaiseStep::FrontUnknown);
    // The window number now belongs to another app's window.
    assert_eq!(raise_step(&order, 2, 6, Some(8)), RaiseStep::NotOnDisplay);
}

#[test]
fn a_frame_write_is_judged_by_the_frame_after_it() {
    let before = Rect::new(38.0, 38.0, 1281.0, 772.0);
    let asked = Rect::new(0.0, 30.0, 960.0, 770.0);
    assert_eq!(frame_write(before, asked, asked), FrameWrite::Took);
    // Rounded by the app.
    assert_eq!(
        frame_write(before, asked, Rect::new(0.0, 30.5, 960.0, 769.0)),
        FrameWrite::Took
    );
    // Moved and resized, but kept a minimum height: #167's Dia window.
    assert_eq!(
        frame_write(before, asked, Rect::new(0.0, 30.0, 960.0, 790.0)),
        FrameWrite::Partly
    );
    // Moved only.
    assert_eq!(
        frame_write(before, asked, Rect::new(0.0, 30.0, 1281.0, 772.0)),
        FrameWrite::Partly
    );
    assert_eq!(frame_write(before, asked, before), FrameWrite::Unchanged);
    // Asked for the frame it had: that is taking it.
    assert_eq!(frame_write(before, before, before), FrameWrite::Took);
}

#[test]
fn an_app_is_named_by_its_owner_its_name_or_its_bundle_id() {
    let wecom = |wanted| {
        NamedApp::new(wanted, None).is_app("WeCom", Some("企业微信"), Some("com.tencent.WeWorkMac"))
    };
    for wanted in [
        "WeCom",
        "wecom",
        "企业微信",
        "com.tencent.weworkmac",
        " WeCom ",
    ] {
        assert!(wecom(wanted), "{wanted}");
    }
    for wanted in ["WeWork", "", "  ", "com.tencent"] {
        assert!(!wecom(wanted), "{wanted}");
    }
    assert!(NamedApp::new("Field", None).is_owner("Field"));
    assert!(!NamedApp::new("企业微信", None).is_owner("WeCom"));
}

#[test]
fn a_path_or_installed_name_matches_by_the_bundle_id_it_resolved_to() {
    let by_path = NamedApp::new(
        "/tmp/e2e/Field.app",
        Some("app.agentscreen.e2e.field".into()),
    );
    assert!(by_path.is_app("Field", Some("Field"), Some("app.agentscreen.e2e.Field")));
    assert!(!by_path.is_app("Other", Some("Other"), Some("com.example.other")));
    assert!(
        !by_path.is_app("Field", Some("Field"), None),
        "no bundle id to compare"
    );
}

#[test]
fn a_window_off_screen_is_named_for_why_it_is() {
    use PutAway::*;
    // Accessibility lists a minimized window, and a hidden app's.
    assert_eq!(PutAway::of(true, true, false, 1), Minimized);
    assert_eq!(PutAway::of(true, true, true, 1), Hidden);
    assert_eq!(PutAway::of(true, false, true, -1), Hidden);
    // It doesn't list one on another Space, or one the app ordered out.
    assert_eq!(PutAway::of(false, false, false, 1), OtherSpace);
    assert_eq!(PutAway::of(false, false, false, 0), Closed);
    assert_eq!(PutAway::of(false, false, true, 0), Closed);
    assert_eq!(PutAway::of(false, false, false, -1), Unknown);
    assert!(Minimized.comes_out() && !Hidden.comes_out());
    assert!(!OtherSpace.comes_out() && !Closed.comes_out() && !Unknown.comes_out());
    assert!(Minimized.recoverable() && Hidden.recoverable() && OtherSpace.recoverable());
    assert!(!Closed.recoverable() && !Unknown.recoverable());
    assert!(Minimized.rank() < OtherSpace.rank() && OtherSpace.rank() < Closed.rank());
}

#[test]
fn each_not_found_says_what_was_searched_or_where_the_window_is() {
    let unknown = no_app_window("WeWork", &AppSighting::Unknown);
    assert!(unknown.contains("\"WeWork\"") && unknown.contains("bundle id"));
    assert!(
        !unknown.contains("is running"),
        "claims only what it checked"
    );
    let name = || "企业微信".to_string();
    let closed = no_app_window("企业微信", &AppSighting::NoWindow { name: name() });
    assert!(closed.starts_with("企业微信 is running"));
    // #162, #413: place_window reopened it itself; the text says it failed.
    assert!(closed.contains("closed") && closed.contains("reopening"));
    let away = |why| no_app_window("企业微信", &AppSighting::PutAway { name: name(), why });
    assert_eq!(away(PutAway::Closed), closed);
    assert!(away(PutAway::Minimized).contains("minimized to the Dock"));
    assert!(away(PutAway::Hidden).contains("is hidden"));
    assert!(away(PutAway::OtherSpace).contains("another macOS Space"));
    assert!(!away(PutAway::OtherSpace).contains("minimized"));
    let panels = no_app_window("企业微信", &AppSighting::OnlyPanels { name: name() });
    assert!(panels.contains("panels or dialogs") && !panels.contains("none of its windows"));
    assert!(
        no_app_window("Field", &AppSighting::OnThisDisplay { window_id: 9 }).contains("window_id")
    );
    assert!(
        no_app_window("UTM", &AppSighting::NotRunning { name: "UTM".into() })
            .contains("launch_app")
    );
    assert!(no_window(7, &WindowSighting::Gone).starts_with("no window has id 7"));
    assert!(no_window(7, &WindowSighting::OffScreen(PutAway::Minimized)).contains("Dock"));
    assert!(
        no_window(7, &WindowSighting::OffScreen(PutAway::OtherSpace))
            .contains("another macOS Space")
    );
    assert!(no_window(7, &WindowSighting::OffScreen(PutAway::Closed)).contains("is closed"));
    let other = no_window(7, &WindowSighting::OnAgentDisplay(Holder::OtherSession));
    assert!(other.starts_with("window 7 is on another Agent Display"));
    assert!(
        no_window(
            7,
            &WindowSighting::NotDocument {
                app: "WeCom".into()
            }
        )
        .starts_with("window 7 (WeCom) is a panel")
    );
}

#[test]
fn only_a_display_another_session_holds_is_blamed_on_one() {
    use Holder::*;
    assert_eq!(Holder::of_all([OtherSession, OtherSession]), OtherSession);
    assert_eq!(Holder::of_all([OtherSession, Review]), Review);
    assert_eq!(Holder::of_all([OtherSession, Other]), Other);
    assert_eq!(Holder::of_all([]), Other);
    assert_eq!(Holder::of_all([OtherSession, Review, Mine]), Mine);
    for text in [
        no_app_window("Field", &AppSighting::OnAgentDisplay(Mine)),
        no_window(7, &WindowSighting::OnAgentDisplay(Mine)),
    ] {
        assert!(
            text.contains("of your") || text.contains("your other"),
            "{text}"
        );
        assert!(!text.contains("session holds"), "{text}");
    }
    assert!(!no_window(7, &WindowSighting::OnAgentDisplay(Mine)).contains("operating"));
    for holder in [Review, Other] {
        let app = no_app_window("WeCom", &AppSighting::OnAgentDisplay(holder));
        let window = no_window(7, &WindowSighting::OnAgentDisplay(holder));
        for text in [&app, &window] {
            assert!(!text.contains("session holds"), "{text}");
            assert!(!text.contains("sessions hold"), "{text}");
            assert!(text.contains("place_window again"), "{text}");
        }
    }
    // #161: the session's own ended display, waiting for review.
    assert!(
        no_app_window("WeCom", &AppSighting::OnAgentDisplay(Review))
            .contains("waiting for the user to review it")
    );
    assert!(
        no_app_window("WeCom", &AppSighting::OnAgentDisplay(OtherSession))
            .contains("other agent sessions hold")
    );
    let named = no_window_named(
        7,
        &WindowSighting::OnAgentDisplay(OtherSession),
        Some("Codex · Check logs"),
    );
    assert!(named.contains("Codex · Check logs"), "{named}");
    let named_app = no_app_window_named(
        "Chrome",
        &AppSighting::OnAgentDisplay(Review),
        Some(("Claude Code · Docs", 1)),
    );
    assert!(named_app.contains("Claude Code · Docs"), "{named_app}");
    let joined = join_holder_labels([
        "Codex · Check logs",
        "Claude Code · Docs",
        "Codex · Check logs",
    ]);
    assert_eq!(
        joined.as_ref().map(|(s, c)| (s.as_str(), *c)),
        Some(("Codex · Check logs and Claude Code · Docs", 2))
    );
    let multi = no_app_window_named(
        "Chrome",
        &AppSighting::OnAgentDisplay(OtherSession),
        joined.as_ref().map(|(s, c)| (s.as_str(), *c)),
    );
    assert!(
        multi.contains("Codex · Check logs and Claude Code · Docs"),
        "{multi}"
    );
    assert!(multi.contains("other agent sessions hold"), "{multi}");

    // L4: a single holder whose task title contains " and " is still singular.
    let single_with_and = join_holder_labels(["Claude Code · Search and replace"]);
    let msg_and = no_app_window_named(
        "Chrome",
        &AppSighting::OnAgentDisplay(OtherSession),
        single_with_and.as_ref().map(|(s, c)| (s.as_str(), *c)),
    );
    assert!(
        msg_and.contains("which another agent session holds"),
        "{msg_and}"
    );
}

/// 2026-12-11: `WeChat` sat on a display the user made with Peek's +,
/// and `place_window` told the agent "isn't yours. Ask the user to bring
/// one to their screen". The agent gave up and called it closed.
/// `place_window` opens the card itself, so no answer about a window it
/// can take or ask for sends the agent to the user.
#[test]
fn a_window_place_window_can_take_or_ask_for_never_sends_the_agent_to_the_user() {
    use Holder::*;
    assert_eq!(Holder::of_all([OtherSession, Unheld]), Unheld);
    assert_eq!(Holder::of_all([Unheld, Review]), Review);
    assert_eq!(Holder::of_all([Unheld, Mine]), Mine);
    assert_eq!(Holder::of_all([Unheld, Other]), Unheld);
    for holder in [Unheld, Review, OtherSession] {
        let label = Some(("Agent Screen 1", 1));
        for text in [
            no_app_window("WeChat", &AppSighting::OnAgentDisplay(holder)),
            no_app_window_named("WeChat", &AppSighting::OnAgentDisplay(holder), label),
            no_window(7, &WindowSighting::OnAgentDisplay(holder)),
            no_window_named(
                7,
                &WindowSighting::OnAgentDisplay(holder),
                Some("Agent Screen 1"),
            ),
        ] {
            for banned in ["Ask the user", "ask the user", "isn't yours", "closed."] {
                assert!(!text.contains(banned), "{text:?} contains {banned:?}");
            }
            assert!(text.contains("Call place_window again"), "{text}");
        }
    }
    let unheld = no_app_window_named(
        "WeChat",
        &AppSighting::OnAgentDisplay(Unheld),
        Some(("Agent Screen 1", 1)),
    );
    assert!(
        unheld.contains("Agent Screen 1, an Agent Display no agent session uses"),
        "{unheld}"
    );
    assert!(unheld.contains("Autonomy Mode"), "{unheld}");
    let held = no_window(7, &WindowSighting::OnAgentDisplay(OtherSession));
    assert!(
        held.contains("Window Turn") && !held.contains("asks the user"),
        "{held}"
    );
}

#[test]
fn no_off_screen_answer_asks_the_user_to_bring_a_window_up() {
    let name = || "WeChat".to_string();
    let mut texts = vec![no_app_window(
        "WeChat",
        &AppSighting::NoWindow { name: name() },
    )];
    for why in [
        PutAway::Minimized,
        PutAway::Hidden,
        PutAway::Closed,
        PutAway::OtherSpace,
        PutAway::Unknown,
    ] {
        texts.push(no_app_window(
            "WeChat",
            &AppSighting::PutAway { name: name(), why },
        ));
        texts.push(no_window(806, &WindowSighting::OffScreen(why)));
    }
    for text in texts {
        for banned in [
            "Ask the user",
            "ask the user",
            "Dock icon",
            "request_help",
            "Space they are on",
            "click it in the Dock",
            "show the app",
        ] {
            assert!(!text.contains(banned), "{text:?} contains {banned:?}");
        }
    }
}

#[test]
fn reports_stranded_hosted_panel_when_no_document_window_exists() {
    let candidates = [CandidateWindow {
        window_id: 47463,
        kind: WindowKind::HostedPanel,
    }];
    assert_eq!(
        select_candidates(None, &candidates),
        CandidatePlan::OnlyHostedPanels {
            panel_ids: vec![47463],
        }
    );
    let msg = no_app_window_named(
        "WeChat",
        &AppSighting::OnlyHostedPanels {
            name: "WeChat".into(),
            holder: Some(Holder::Review),
        },
        Some(("Agent Screen 1", 1)),
    );
    assert!(msg.contains("open or save panel"), "{msg}");
    assert!(msg.contains("Agent Screen 1"), "{msg}");
    assert!(msg.contains("dismiss"), "{msg}");
    assert!(!msg.contains("Call place_window again"), "{msg}");
}

#[test]
fn explicit_window_id_for_hosted_panel_returns_unmovable_panel_reason() {
    let candidates = [
        CandidateWindow {
            window_id: 47463,
            kind: WindowKind::HostedPanel,
        },
        CandidateWindow {
            window_id: 34803,
            kind: WindowKind::Document,
        },
    ];
    assert_eq!(
        select_candidates(Some(47463), &candidates),
        CandidatePlan::ExplicitHostedPanel { window_id: 47463 }
    );
    let msg = no_window_named(
        47463,
        &WindowSighting::HostedPanel {
            app: Some("WeChat".into()),
            holder: Some(Holder::Review),
        },
        Some("Agent Screen 1"),
    );
    assert!(msg.contains("47463"), "{msg}");
    assert!(msg.contains("open or save panel"), "{msg}");
    assert!(msg.contains("cannot move"), "{msg}");
    assert!(msg.contains("dismiss"), "{msg}");
    assert!(!msg.contains("Call place_window again"), "{msg}");
}

#[test]
fn held_window_filtering_skips_orphan_hosted_panel_on_review_display() {
    use Holder::*;

    // When a Review Display holds only an orphan NSOpenPanel (no movable
    // document window), held-window filtering yields OnlyHostedPanels so
    // `place_window` does not route into `take_held` and instead falls
    // through to `put_away()` / `reopen_for_place`.
    let orphan_only = [CandidateWindow {
        window_id: 47463,
        kind: WindowKind::HostedPanel,
    }];
    assert_eq!(
        select_candidates(None, &orphan_only),
        CandidatePlan::OnlyHostedPanels {
            panel_ids: vec![47463],
        }
    );

    // If a movable document window also sits on a held display alongside an
    // orphan hosted panel, only the movable window is selected for `take_held`.
    let panel_and_doc = [
        CandidateWindow {
            window_id: 47463,
            kind: WindowKind::HostedPanel,
        },
        CandidateWindow {
            window_id: 34803,
            kind: WindowKind::Document,
        },
    ];
    assert_eq!(
        select_candidates(None, &panel_and_doc),
        CandidatePlan::Movable {
            indices: vec![1],
            skipped_panels: vec![47463],
        }
    );

    // Every holder variant produces a truthful non-looping message for
    // `OnlyHostedPanels` and `HostedPanel`.
    for holder in [
        None,
        Some(Mine),
        Some(Review),
        Some(Unheld),
        Some(OtherSession),
        Some(Other),
    ] {
        let app_msg = no_app_window_named(
            "WeChat",
            &AppSighting::OnlyHostedPanels {
                name: "WeChat".into(),
                holder,
            },
            Some(("Agent Screen 1", 1)),
        );
        let win_msg = no_window_named(
            47463,
            &WindowSighting::HostedPanel {
                app: if matches!(holder, Some(OtherSession | Other)) {
                    None
                } else {
                    Some("WeChat".into())
                },
                holder,
            },
            Some("Agent Screen 1"),
        );
        for text in [&app_msg, &win_msg] {
            assert!(text.contains("open or save panel"), "{text}");
            assert!(!text.contains("Call place_window again"), "{text}");
        }
        if matches!(holder, Some(OtherSession | Other)) {
            assert!(!win_msg.contains("WeChat"), "{win_msg}");
        }
    }
}

#[test]
fn a_placement_waits_long_only_when_something_may_move_the_window_again() {
    let total = |manager, changed, left| {
        let watch = watch_placed(manager, changed, left);
        assert!(watch.looks >= STAYED);
        watch.every * watch.looks
    };
    assert_eq!(total(true, true, false).as_millis(), 1500);
    assert_eq!(total(true, false, false).as_millis(), 500);
    assert_eq!(total(false, true, false).as_millis(), 100);
    assert_eq!(total(false, false, false).as_millis(), 100);
    assert_eq!(total(false, false, true).as_millis(), 1500);
}

#[test]
fn a_covered_window_comes_in_front_of_other_apps_windows() {
    const USER: Option<i32> = Some(9);
    let at = |window, pid, x: f64| Stacked {
        window,
        pid,
        bounds: Rect::new(x, 0.0, 100.0, 100.0),
        system: false,
        hosted: false,
    };
    let covered = [at(1, 10, 50.0), at(2, 20, 0.0)];
    assert_eq!(
        bring_forward(&covered, 2, 20, &[], USER),
        Forward::Raise(vec![2])
    );
    // Beside it, in front of it already, or not on the display.
    let beside = [at(1, 10, 200.0), at(2, 20, 0.0)];
    assert_eq!(bring_forward(&beside, 2, 20, &[], USER), Forward::Clear);
    assert_eq!(bring_forward(&covered, 1, 10, &[], USER), Forward::Clear);
    assert_eq!(bring_forward(&covered, 3, 30, &[], USER), Forward::Clear);
    assert_eq!(bring_forward(&covered, 2, 30, &[], USER), Forward::Clear);
    // Its app's dialog stays above it, and alone covers nothing.
    let dialog = [
        at(4, 20, 0.0),
        at(1, 10, 0.0),
        at(3, 20, 0.0),
        at(2, 20, 0.0),
    ];
    assert_eq!(
        bring_forward(&dialog, 2, 20, &[], USER),
        Forward::Raise(vec![2, 3, 4])
    );
    assert_eq!(
        bring_forward(&dialog[2..], 2, 20, &[], USER),
        Forward::Clear
    );
    // Nothing goes above the user's front app.
    for front in [Some(10), Some(20), None] {
        assert_eq!(bring_forward(&covered, 2, 20, &[], front), Forward::Stuck);
    }
    // Nor above a macOS prompt, be it over another window of the app.
    let prompt = |x| Stacked {
        system: true,
        ..at(5, 50, x)
    };
    let over_it = [prompt(50.0), at(2, 20, 0.0)];
    assert_eq!(bring_forward(&over_it, 2, 20, &[], USER), Forward::Stuck);
    let over_dialog = [
        prompt(300.0),
        at(3, 20, 300.0),
        at(1, 10, 0.0),
        at(2, 20, 0.0),
    ];
    assert_eq!(
        bring_forward(&over_dialog, 2, 20, &[], USER),
        Forward::Stuck
    );
    let elsewhere = [prompt(300.0), at(1, 10, 0.0), at(2, 20, 0.0)];
    assert_eq!(
        bring_forward(&elsewhere, 2, 20, &[], USER),
        Forward::Raise(vec![2])
    );
}

/// App 20's windows over window 2; `attached` pairs a window with the one it
/// belongs to, and `dialogs` stand alone.
fn apart_over(order: &[Stacked], attached: &[(u32, u32)], dialogs: &[u32]) -> Vec<u32> {
    let root = |id| {
        let to = attached.iter().find(|&&(child, _)| child == id);
        Some(to.map_or(id, |&(_, parent)| parent))
    };
    apart(order, 2, 20, root, |id| !dialogs.contains(&id))
}

#[test]
fn a_covered_window_comes_in_front_of_its_apps_other_documents() {
    let at = |window, x: f64| Stacked {
        window,
        pid: 20,
        bounds: Rect::new(x, 0.0, 100.0, 100.0),
        system: false,
        hosted: false,
    };
    let forward = |order: &[Stacked], apart: &[u32]| bring_forward(order, 2, 20, apart, Some(9));

    // Another document goes behind, with the sheet attached to it.
    let order = [at(4, 0.0), at(3, 50.0), at(2, 0.0)];
    let found = apart_over(&order, &[(4, 3)], &[]);
    assert_eq!(found, [4, 3]);
    assert_eq!(forward(&order, &found), Forward::Raise(vec![2]));

    // The window's own sheet stays above it, and so does a lone dialog.
    for (attached, dialogs) in [(&[(4, 2)][..], &[][..]), (&[], &[4])] {
        let found = apart_over(&order, attached, dialogs);
        assert_eq!(found, [3]);
        assert_eq!(forward(&order, &found), Forward::Raise(vec![2, 4]));
        assert_eq!(forward(&[order[0], order[2]], &[]), Forward::Clear);
    }

    // A file panel another process draws is a dialog whatever it reads as.
    let panel = Stacked {
        hosted: true,
        ..at(4, 0.0)
    };
    assert!(apart_over(&[panel, at(2, 0.0)], &[], &[]).is_empty());

    // The user's front app keeps its order, so the window stays covered.
    assert_eq!(
        bring_forward(&order, 2, 20, &[4, 3], Some(20)),
        Forward::Stuck
    );
}

#[test]
fn an_apps_windows_are_read_only_while_one_covers_another() {
    let at = |window, x: f64| Stacked {
        window,
        pid: 20,
        bounds: Rect::new(x, 0.0, 100.0, 100.0),
        system: false,
        hosted: false,
    };
    let unread = |order: &[Stacked]| {
        apart(
            order,
            2,
            20,
            |_| unreachable!("root"),
            |_| unreachable!("ordinary"),
        )
    };
    assert!(unread(&[at(3, 200.0), at(2, 0.0)]).is_empty());
    assert!(unread(&[at(2, 0.0), at(3, 0.0)]).is_empty());
    assert!(unread(&[at(3, 0.0)]).is_empty());
    // Nothing goes behind a window while its own place can't be read.
    let covered = [at(3, 0.0), at(2, 0.0)];
    assert!(apart(&covered, 2, 20, |_| None, |_| true).is_empty());
}

#[test]
fn a_press_misses_the_named_window_in_another_document_only() {
    let hit = |window, hosted| Stacked {
        window,
        pid: 20,
        bounds: Rect::new(300.0, 0.0, 100.0, 100.0),
        system: false,
        hosted,
    };
    // Window 4 is attached to 3, and 5 to the named 2.
    let root = |id| match id {
        4 => 3,
        5 => 2,
        id => id,
    };
    let misses = |id, hosted, says| misses(&hit(id, hosted), false, 2, root, |_| says);
    for window in [3, 4] {
        for says in [Described::Document, Described::Nothing, Described::Unread] {
            assert!(misses(window, false, says), "{says:?}");
        }
        assert!(!misses(window, false, Described::Other));
    }
    let floating = |says| super::misses(&hit(3, false), true, 2, root, |_| says);
    assert!(floating(Described::Document), "a document kept on top");
    assert!(floating(Described::Unread), "it may be one");
    assert!(!floating(Described::Nothing), "a list the app draws");
    assert!(!floating(Described::Other), "a palette");
    assert!(!misses(2, false, Described::Document), "the named window");
    assert!(!misses(5, false, Described::Document), "its own sheet");
    assert!(
        !misses(6, true, Described::Nothing),
        "a file panel on its own"
    );
    assert!(
        misses(4, true, Described::Document),
        "the other document's panel"
    );
}
