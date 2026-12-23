use super::displays::changes::{
    SafetyTimerStep, count_holds, hold_change_counting, safety_timer_step,
};
use super::input::keyboard::refused_error;
use super::input::keyboard_borrow::borrow_stopped;
use super::input::{Arm, finish_arm};
use super::launch::file_target;
use super::launch::running::waited_long_enough;
use super::windows::apply_frame_request;
use super::wire::read_scope;
use super::{Args, Params, needs_permissions, reply, turn_refused};
use crate::control::server::ControlError;
use crate::mac::ax;
use crate::model::{FrameRequest, Rect, shot_scale};
use serde_json::json;
use std::time::{Duration, Instant};

#[test]
fn reading_text_preserves_pending_input_and_popup_holds() {
    use agent_screen_mcp::protocol::ControlMethod;
    use agent_screen_model::popup_hold::is_next_input;

    for (action, writes) in [("read_text", false), ("press", true), ("set_value", true)] {
        let params = json!({"displayId":7,"windowId":8,"element":1,"action":action});
        let call = super::parse_call_meta(
            Some(ControlMethod::ElementAction),
            params.as_object().unwrap(),
        )
        .unwrap();
        let method = call.effects.unwrap();
        assert_eq!(method.replaces_front_queue_on_start(), writes);
        assert_eq!(is_next_input(method.display_op().unwrap()), writes);
        assert_eq!(method.clears_shown_popups_on_ok(), writes);
        assert_eq!(method.focuses_target_window(), writes);
    }
}

#[cfg(test)]
mod borrow_stopped_tests {
    use super::borrow_stopped;
    use crate::mac::ime::{BorrowOutcome, Typed};

    fn outcome(typed: Typed, restored: bool) -> BorrowOutcome {
        BorrowOutcome { typed, restored }
    }

    #[test]
    fn a_finished_borrow_reports_nothing() {
        assert_eq!(borrow_stopped(outcome(Typed::All, true), 250), None);
        assert_eq!(borrow_stopped(outcome(Typed::All, false), 250), None);
    }

    #[test]
    fn only_a_touch_is_reported_as_the_users() {
        let said = |typed| borrow_stopped(outcome(typed, true), 250).expect("it stopped");
        assert!(said(Typed::Stopped(245)).starts_with("the user touched the keyboard or pointer"));
        assert!(said(Typed::Halted(245)).starts_with("the user pressed Stop"));
        for (typed, begins) in [
            (
                Typed::Revoked(245),
                "the Mac locked, slept, or switched sessions",
            ),
            (
                Typed::ModeChanged(245),
                "the user changed the Autonomy Mode",
            ),
            (
                Typed::ObserverLost(245),
                "the input observer stopped watching",
            ),
            (
                Typed::HoldLost(245),
                "the armed hold stopped protecting the user's keys",
            ),
            (
                Typed::TimeLimit(245),
                "typing through the input method reached the time limit",
            ),
            (
                Typed::FocusLost(245),
                "another app or window took keyboard focus",
            ),
            (Typed::SecureInput(245), "secure input turned on"),
        ] {
            let said = said(typed);
            assert!(said.starts_with(begins), "{said}");
            assert!(!said.contains("touched"), "{said}");
            assert!(!said.contains("the user pressed"), "{said}");
        }
    }

    #[test]
    fn failed_handback_never_claims_front_is_restored() {
        for typed in [
            Typed::Halted(7),
            Typed::Revoked(7),
            Typed::ModeChanged(7),
            Typed::Stopped(7),
            Typed::ObserverLost(7),
            Typed::HoldLost(7),
            Typed::TimeLimit(7),
            Typed::FocusLost(7),
            Typed::SecureInput(7),
        ] {
            let ok = borrow_stopped(outcome(typed, true), 250).expect("stopped");
            assert!(ok.contains("in front again"), "{ok}");
            let failed = borrow_stopped(outcome(typed, false), 250).expect("stopped");
            assert!(!failed.contains("in front again"), "{failed}");
            assert!(
                failed.contains("couldn't be confirmed back in front"),
                "{failed}"
            );
        }
    }

    #[test]
    fn every_reason_counts_the_keys_and_reads_differently() {
        let all = [
            Typed::Halted(7),
            Typed::Revoked(7),
            Typed::ModeChanged(7),
            Typed::Stopped(7),
            Typed::ObserverLost(7),
            Typed::HoldLost(7),
            Typed::TimeLimit(7),
            Typed::FocusLost(7),
            Typed::SecureInput(7),
        ]
        .map(|typed| borrow_stopped(outcome(typed, true), 250).expect("it stopped"));
        for (n, said) in all.iter().enumerate() {
            assert!(said.contains("after 7 of 250 keys"), "{said}");
            assert!(all.iter().skip(n + 1).all(|other| other != said));
        }
    }
}

#[cfg(test)]
mod launch_tests {
    use super::*;

    fn ago(ms: u64) -> Instant {
        Instant::now()
            .checked_sub(Duration::from_millis(ms))
            .expect("monotonic clock exceeds test offset")
    }

    #[test]
    fn subtree_socket_scope_rejects_invalid_numbers() {
        for value in [json!(-1), json!(1.5), json!("2"), json!(true)] {
            for key in ["root", "maxDepth"] {
                let mut p = Params::new();
                p.insert(key.into(), value.clone());
                assert!(read_scope(&Args::new(&p)).is_err());
            }
        }
        let p = json!({"root": 0, "maxDepth": 2})
            .as_object()
            .unwrap()
            .clone();
        assert_eq!(
            read_scope(&Args::new(&p)).unwrap(),
            agent_screen_model::tree::Scope {
                root: Some(0),
                max_depth: Some(2)
            }
        );
    }

    #[test]
    fn routes_file_urls() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a b.html");
        fs_err::write(&file, "x").unwrap();
        let url = format!("file://{}", file.to_string_lossy().replace(' ', "%20"));
        let path = Some(file.to_string_lossy().into_owned());
        // Not a browser: the path, with or without a fragment or query.
        assert_eq!(file_target(Some(&url), false).unwrap(), path);
        assert_eq!(file_target(Some(&format!("{url}#x")), false).unwrap(), path);
        assert_eq!(
            file_target(Some(&format!("{url}?q=1")), false).unwrap(),
            path
        );
        // A browser keeps the URL, and gets one for a path (#168).
        assert_eq!(file_target(Some(&format!("{url}#x")), true).unwrap(), None);
        assert_eq!(
            file_target(path.as_deref(), true).unwrap(),
            Some(agent_screen_model::launch::file_url(
                path.as_deref().unwrap()
            ))
        );
        // An app that isn't a browser opens the path as it is.
        assert_eq!(file_target(path.as_deref(), false).unwrap(), None);
        // Missing files fail for both; other targets pass through.
        assert!(file_target(Some("file:///no/such/file.html"), true).is_err());
        assert_eq!(
            file_target(Some("https://example.com"), false).unwrap(),
            None
        );
        assert_eq!(file_target(None, false).unwrap(), None);
    }

    #[test]
    fn reads_file_urls() {
        assert_eq!(
            ax::file_url_path("file:///Users/me/My%20Notes/a%C3%A9.txt"),
            Some(std::path::PathBuf::from("/Users/me/My Notes/aé.txt"))
        );
        assert_eq!(
            ax::file_url_path("file://localhost/tmp/x/"),
            Some(std::path::PathBuf::from("/tmp/x"))
        );
        assert_eq!(ax::file_url_path("https://example.com"), None);
        // A page's query and fragment aren't part of its file.
        assert_eq!(
            ax::file_url_path("file:///tmp/a.html#sec"),
            Some(std::path::PathBuf::from("/tmp/a.html"))
        );
        assert_eq!(
            ax::file_url_path("file:///tmp/a%2Fb.html?q=1"),
            Some(std::path::PathBuf::from("/tmp/a/b.html"))
        );
    }

    #[test]
    fn a_running_app_gets_a_short_turn() {
        // Command-N: 3 s from the key press.
        assert!(!waited_long_enough(true, ago(1000), ago(1500), None));
        assert!(waited_long_enough(true, ago(3500), ago(4000), None));
        // A file: 2 s from when `open` returned...
        assert!(!waited_long_enough(
            false,
            ago(0),
            ago(1000),
            Some(ago(500))
        ));
        assert!(waited_long_enough(
            false,
            ago(0),
            ago(3000),
            Some(ago(2500))
        ));
        // ...and 4 s from the request at most, even while `open` runs.
        assert!(!waited_long_enough(false, ago(0), ago(3000), None));
        assert!(waited_long_enough(false, ago(0), ago(4500), None));
    }
}

#[cfg(test)]
mod frame_request_tests {
    use super::*;

    #[test]
    fn actual_frame_writer_receives_usable_geometry_and_no_default_write() {
        let area = Rect::new(4448.0, -1931.0, 1440.0, 900.0);
        let scale = shot_scale((1440.0, 900.0));
        let full = FrameRequest {
            x: Some(0.0),
            y: Some(0.0),
            width: Some(1356.0),
            height: Some(848.0),
        };
        let mut written = None;
        assert!(
            apply_frame_request(full, area, area, scale, 33.0, |frame| {
                written = Some(frame);
                Ok(())
            })
            .unwrap()
        );
        let frame = written.unwrap();
        assert_eq!(frame.y, -1898.0);
        assert_eq!(frame.height, 867.0);
        assert_eq!(frame.max_y(), area.max_y());
        let mut again = None;
        apply_frame_request(full, frame, area, scale, 33.0, |frame| {
            again = Some(frame);
            Ok(())
        })
        .unwrap();
        assert_eq!(
            again, written,
            "repeating the same explicit placement is idempotent"
        );
        assert!(
            !apply_frame_request(
                FrameRequest::default(),
                area,
                area,
                scale,
                33.0,
                |_| panic!("a default placement must not resize a window")
            )
            .unwrap()
        );
        let ordinary = Rect::new(4500.0, -1800.0, 800.0, 600.0);
        let partial = FrameRequest {
            x: Some(80.0),
            ..Default::default()
        };
        assert!(
            !apply_frame_request(partial, ordinary, area, scale, 33.0, |frame| {
                assert_eq!(frame.x, area.x + 80.0 / scale);
                assert_eq!(frame.y, ordinary.y);
                assert_eq!(frame.width, ordinary.width);
                assert_eq!(frame.height, ordinary.height);
                Ok(())
            })
            .unwrap()
        );
        assert!(
            !apply_frame_request(full, area, area, scale, 0.0, |frame| {
                assert_eq!(frame, full.resolve(area, area, scale));
                Ok(())
            })
            .unwrap()
        );
    }
}

#[cfg(test)]
mod key_window_refusal_tests {
    use crate::mac::input::Refused;
    use agent_screen_model::key_window::RefusedWindow;

    #[test]
    fn a_refusal_names_the_focused_window_and_what_to_do_instead() {
        let refused = Refused {
            app: "TextEdit".into(),
            window: RefusedWindow::Named("Notes".into()),
        };
        let message = super::refused_error(&refused, 7).message;
        assert!(
            message.contains(r#"TextEdit's focused window, "Notes", is not on an Agent Display"#)
        );
        assert!(message.contains("refused the keys before sending any"));
        assert!(message.contains("insert_text or set_value"));
        assert!(message.contains("display 7"));
    }

    #[test]
    fn a_refusal_says_when_accessibility_named_no_window() {
        let refused = Refused {
            app: "TextEdit".into(),
            window: RefusedWindow::Unknown,
        };
        let message = super::refused_error(&refused, 7).message;
        assert!(message.contains("Accessibility could not say which window of TextEdit has focus"));
    }

    #[test]
    fn a_refusal_for_unlisted_focused_id_reports_the_id_not_unknown_focus() {
        let refused = Refused {
            app: "WeCom".into(),
            window: RefusedWindow::Unlisted(49301),
        };
        let message = super::refused_error(&refused, 190).message;
        assert!(
            message.contains(
                "WeCom's focused window (window 49301) could not be verified on an Agent Display"
            ),
            "{message}"
        );
        assert!(
            !message.contains("Accessibility could not say"),
            "{message}"
        );
    }
}

#[cfg(test)]
mod handle_one_arm_tests {
    use super::{Arm, ControlError, finish_arm, reply};
    use serde_json::json;

    #[test]
    fn finish_arm_refreshes_only_for_tail_outcomes() {
        let mut refreshed = 0;
        let ok = finish_arm(Ok(Arm::Finish(Ok(json!({ "windowId": 1 })))), || {
            refreshed += 1;
        })
        .unwrap();
        assert_eq!(refreshed, 1);
        assert_eq!(ok.get("windowId"), Some(&json!(1)));

        let err = finish_arm(
            Ok(Arm::Finish(Err(ControlError::not_found("none")))),
            || {
                refreshed += 1;
            },
        );
        assert_eq!(refreshed, 2);
        assert!(err.is_err());

        let early_ok = finish_arm(Ok(Arm::Early(reply(json!({ "route": "queued" })))), || {
            refreshed += 1;
        })
        .unwrap();
        assert_eq!(refreshed, 2);
        assert_eq!(early_ok.get("route"), Some(&json!("queued")));

        let early_err = finish_arm(Ok(Arm::Early(Err(ControlError::takeover("user")))), || {
            refreshed += 1;
        });
        assert_eq!(refreshed, 2);
        assert!(early_err.is_err());

        let propagated_err = finish_arm(Err(ControlError::invalid("bad")), || {
            refreshed += 1;
        });
        assert_eq!(refreshed, 2);
        assert!(propagated_err.is_err());
    }

    #[test]
    fn change_count_hold_keeps_safety_timer_waiting_across_threads_until_released() {
        use super::{SafetyTimerStep, count_holds, hold_change_counting, safety_timer_step};
        use std::sync::mpsc;

        let id = 4242;
        assert_eq!(count_holds(id), 0);
        assert_eq!(
            safety_timer_step(true, count_holds(id)),
            SafetyTimerStep::StopCounting
        );

        // Take a hold on a background thread and verify visibility on the test
        // thread, then move the hold across threads and drop it on the test
        // thread so cross-thread create/drop never drifts.
        let (ready_tx, ready_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let bg_hold = hold_change_counting(id);
            ready_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            bg_hold
        });
        ready_rx.recv().unwrap();

        assert_eq!(count_holds(id), 1);
        assert_eq!(
            safety_timer_step(true, count_holds(id)),
            SafetyTimerStep::KeepWaiting
        );
        assert_eq!(
            safety_timer_step(false, count_holds(id)),
            SafetyTimerStep::Superseded
        );

        // Overlapping hold on this thread keeps count at 2 until both drop.
        let settle_hold = hold_change_counting(id);
        assert_eq!(count_holds(id), 2);
        drop(settle_hold);
        assert_eq!(count_holds(id), 1);
        assert_eq!(
            safety_timer_step(true, count_holds(id)),
            SafetyTimerStep::KeepWaiting
        );

        release_tx.send(()).unwrap();
        let moved_hold = worker.join().unwrap();
        assert_eq!(count_holds(id), 1);
        drop(moved_hold);
        assert_eq!(count_holds(id), 0);
        assert_eq!(
            safety_timer_step(true, count_holds(id)),
            SafetyTimerStep::StopCounting
        );
    }
}

#[cfg(test)]
mod permission_tests {
    use agent_screen_mcp::protocol::ControlMethod;

    #[test]
    fn reset_permissions_works_without_the_permissions_it_resets() {
        assert!(!super::needs_permissions(
            "resetPermissions",
            ControlMethod::parse("resetPermissions")
        ));
        assert!(super::needs_permissions(
            "createDisplay",
            ControlMethod::parse("createDisplay")
        ));
        assert!(!super::needs_permissions("debugShow", None));
        assert!(super::needs_permissions("unknownFutureMethod", None));
    }
}

#[cfg(test)]
mod required_params_tests {
    #[test]
    fn negative_element_index_misses_element_zero() {
        let mut numbers = crate::numbers::Numbers::default();
        assert_eq!(numbers.renumber(vec!["first", "second"]), vec![0, 1]);
        assert_eq!(
            crate::control::agent::elements::stale::lookup_numbered(&numbers, 0),
            (Some((0, "first")), true)
        );
        assert_eq!(
            crate::control::agent::elements::stale::lookup_numbered(&numbers, -1),
            (None, false)
        );
        assert_eq!(
            crate::control::agent::elements::stale::lookup_numbered(&numbers, i64::MIN),
            (None, false)
        );
    }
}

#[cfg(test)]
mod turn_refused_tests {
    use super::{ControlError, turn_refused};
    use serde_json::{Map, json};

    fn refused() -> ControlError {
        ControlError::not_found("window 5 is on your display 9, not on display 8")
    }

    #[test]
    fn a_call_that_only_said_the_turn_answers_the_refusal() {
        let mut reply = Ok(Map::new());
        turn_refused(&mut reply, refused(), true);
        assert!(reply.unwrap_err().message.contains("display 9"));
    }

    #[test]
    fn a_disposition_written_before_the_refusal_keeps_its_answer() {
        // A move between the disposition and the turn (#542): the
        // disposition stands, so the reply says only the turn did nothing.
        let mut reply = Ok(Map::from_iter([("handedOver".into(), json!(false))]));
        turn_refused(&mut reply, refused(), false);
        let object = reply.unwrap();
        assert_eq!(object["handedOver"], json!(false));
        assert!(
            object["turnRefused"]
                .as_str()
                .is_some_and(|m| m.contains("display 9"))
        );
    }

    #[test]
    fn an_error_keeps_its_own_message() {
        let mut reply = Err(ControlError::failed("no such display"));
        turn_refused(&mut reply, refused(), true);
        assert_eq!(reply.unwrap_err().message, "no such display");
    }
}

#[cfg(test)]
mod end_display_transaction_tests {
    use super::super::displays::end::{
        EndRequestPlan, classify_end_request, end_transaction_reply,
    };
    use crate::model::{
        DEFAULT_SIZE, Displays, Disposition, EndReason, Home, Origin, Owner, Rect, WindowTarget,
    };
    use agent_screen_model::end_transaction::{
        EndDisplayState, EndDisplayTransaction, EndTransactions, ReviewWindow,
    };
    use rustc_hash::FxHashMap;
    use serde_json::json;

    fn owner(session: &str, conn: u64) -> Owner {
        Owner {
            session_key: session.into(),
            client: "Codex".into(),
            title: "Task".into(),
            connection: conn,
        }
    }

    #[test]
    fn classify_end_request_handles_idempotent_reentrant_transit_swept_and_user_closed() {
        let mut displays = Displays::<()>::default();
        let mut txs = EndTransactions::new();
        let mut sessions = FxHashMap::default();
        sessions.insert(1, "s1".into());
        displays.transit.enabled = true;

        displays.add(7, "Agent 1".into(), DEFAULT_SIZE, Some(owner("s1", 1)), ());
        let lt1 = displays.get(7).unwrap().lifetime;
        let w = WindowTarget {
            pid: 50,
            window_id: 100,
        };
        let home = Home {
            display: None,
            frame: Rect::new(10.0, 10.0, 500.0, 400.0),
            workspace: None,
            minimized: false,
            space: None,
        };
        displays.claim_on(7, w, Origin::HandedOver, Some(home));

        // 1. Live display starts a fresh transaction.
        assert!(matches!(
            classify_end_request(&displays, &txs, &sessions, 1, 7, Some("s1"), |_| false),
            EndRequestPlan::VirtualStart { .. }
        ));

        // 2. While ended and returning, a re-entrant call from the same session joins `(7, lt1)`.
        assert!(displays.end(7, EndReason::Finished));
        assert!(txs.begin(EndDisplayTransaction::new(
            7,
            lt1,
            EndReason::Finished,
            Some("s1".into()),
            Vec::new(),
            [(w, Some("Notes".into()), false)],
        )));
        assert!(matches!(
            classify_end_request(&displays, &txs, &sessions, 1, 7, Some("s1"), |_| false),
            EndRequestPlan::JoinTransaction { lifetime } if lifetime == lt1
        ));
        // Another session cannot join or read s1's transaction.
        assert!(matches!(
            classify_end_request(&displays, &txs, &sessions, 2, 7, Some("s2"), |_| false),
            EndRequestPlan::Error(err) if err.code == "ended"
        ));

        // 3. After parking in place as Transit Display, repeat end_display from s1 joins `(7, lt1)`.
        let cand = displays.transit_candidate(7, &[w]).unwrap();
        assert!(displays.park_in_transit(&cand, &[w], 10));
        txs.confirm_all_parked_in_transit(7, lt1, &[w], 7).unwrap();
        assert!(matches!(
            classify_end_request(&displays, &txs, &sessions, 1, 7, Some("s1"), |_| false),
            EndRequestPlan::JoinTransaction { lifetime } if lifetime == lt1
        ));
        assert!(matches!(
            classify_end_request(&displays, &txs, &sessions, 2, 7, Some("s2"), |_| false),
            EndRequestPlan::Error(_)
        ));

        // 4. After display 7 is swept, repeat end_display from s1 still joins `(7, lt1)`.
        displays.remove(7);
        assert!(matches!(
            classify_end_request(&displays, &txs, &sessions, 1, 7, Some("s1"), |_| false),
            EndRequestPlan::JoinTransaction { lifetime } if lifetime == lt1
        ));

        // 5. After Spare reuse + user close, end_display returns ClosedByUser error (never lt1).
        txs.clear_latest_for_display(7);
        displays.add(7, "Agent 1".into(), DEFAULT_SIZE, Some(owner("s1", 1)), ());
        let lt3 = displays.get(7).unwrap().lifetime;
        assert!(displays.end(7, EndReason::ClosedByUser));
        assert!(txs.begin(EndDisplayTransaction::new(
            7,
            lt3,
            EndReason::ClosedByUser,
            Some("s1".into()),
            Vec::new(),
            Vec::new(),
        )));
        assert!(matches!(
            classify_end_request(&displays, &txs, &sessions, 1, 7, Some("s1"), |_| false),
            EndRequestPlan::Error(err) if err.message.contains("the user closed display 7")
        ));
    }

    #[test]
    fn end_transaction_reply_never_leaks_unconfirmed_transit_or_failed_into_returned() {
        let mut tx = EndDisplayTransaction::new(
            7,
            1,
            EndReason::Finished,
            Some("s1".into()),
            vec![ReviewWindow {
                window_id: 10,
                app: Some("Safari".into()),
                origin: "launched".into(),
                disposition: Some(Disposition::Keep),
                off_screen: None,
            }],
            [
                (
                    WindowTarget {
                        pid: 1,
                        window_id: 20,
                    },
                    Some("Notes".into()),
                    false,
                ),
                (
                    WindowTarget {
                        pid: 2,
                        window_id: 21,
                    },
                    Some("Mail".into()),
                    false,
                ),
                (
                    WindowTarget {
                        pid: 3,
                        window_id: 22,
                    },
                    Some("Slack".into()),
                    false,
                ),
                (
                    WindowTarget {
                        pid: 4,
                        window_id: 23,
                    },
                    Some("Finder".into()),
                    false,
                ),
            ],
        );
        // While all are returning, compat `windows` contains only review window 10.
        let early = end_transaction_reply(&tx, None);
        assert_eq!(early["state"], json!("returning"));
        assert_eq!(early["returned"], json!([]));
        assert_eq!(early["returning"], json!([20, 21, 22, 23]));
        assert_eq!(early["windows"].as_array().unwrap().len(), 1);

        tx.confirm_returned(20).unwrap();
        tx.confirm_transit(21, 9).unwrap();
        tx.fail(22, "window stayed on display").unwrap();
        // Window 23 still returning -> overall state stays `returning`.
        let mid = end_transaction_reply(&tx, None);
        assert_eq!(mid["state"], json!("returning"));
        assert_eq!(mid["returned"], json!([20]));
        assert_eq!(mid["transit"], json!([21]));
        assert_eq!(mid["transitDisplayId"], json!(9));
        assert_eq!(mid["returning"], json!([23]));
        assert_eq!(mid["failed"][0]["windowId"], json!(22));
        assert_eq!(
            mid["failed"][0]["reason"],
            json!("window stayed on display")
        );
        // Compat `windows` includes review window 10 + confirmed-returned 20 ONLY.
        let compat_ids: Vec<u64> = mid["windows"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|w| w["windowId"].as_u64())
            .collect();
        assert_eq!(compat_ids, vec![10, 20]);

        tx.confirm_returned(23).unwrap();
        assert_eq!(tx.state(), EndDisplayState::Failed);
        let final_reply = end_transaction_reply(&tx, None);
        assert_eq!(final_reply["state"], json!("failed"));
        assert_eq!(final_reply["returned"], json!([20, 23]));
        assert_eq!(final_reply["returning"], json!([]));
    }
}
