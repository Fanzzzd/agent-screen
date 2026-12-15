use super::displays::changes::{
    SafetyTimerStep, count_holds, hold_change_counting, safety_timer_step,
};
use super::elements::read_scope;
use super::input::keyboard::refused_error;
use super::input::keyboard_borrow::borrow_stopped;
use super::input::{Arm, finish_arm};
use super::launch::file_target;
use super::launch::running::waited_long_enough;
use super::windows::apply_frame_request;
use super::{Args, Params, needs_permissions, reply, turn_refused};
use crate::control::server::ControlError;
use crate::mac::ax;
use crate::model::{FrameRequest, Rect, shot_scale};
use serde_json::json;
use std::time::{Duration, Instant};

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
                assert!(read_scope(&Args(&p)).is_err());
            }
        }
        let p = json!({"root": 0, "maxDepth": 2})
            .as_object()
            .unwrap()
            .clone();
        assert_eq!(
            read_scope(&Args(&p)).unwrap(),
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
#[expect(clippy::float_cmp, reason = "exact float equality in geometry tests")]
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

    #[test]
    fn a_refusal_names_the_focused_window_and_what_to_do_instead() {
        let refused = Refused {
            app: "TextEdit".into(),
            window: Some("Notes".into()),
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
            window: None,
        };
        let message = super::refused_error(&refused, 7).message;
        assert!(message.contains("Accessibility could not say which window of TextEdit has focus"));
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
    use super::{Args, ControlError, Params, json};

    fn params(value: &serde_json::Value) -> Params {
        value.as_object().cloned().unwrap()
    }

    fn message(error: ControlError) -> String {
        assert_eq!(error.code, "invalid");
        error.message
    }

    #[test]
    fn a_present_string_and_integer_are_returned() {
        let p = params(&json!({ "name": "x", "pid": 7, "float": 7.0 }));
        assert_eq!(Args(&p).require_str("name").unwrap(), "x");
        assert_eq!(Args(&p).require_int("pid").unwrap(), 7);
        assert_eq!(Args(&p).require_int("float").unwrap(), 7);
    }

    #[test]
    fn a_missing_empty_or_mistyped_string_is_an_error() {
        let p = params(&json!({ "empty": "", "number": 3 }));
        for key in ["absent", "empty", "number"] {
            let error = Args(&p).require_str(key).unwrap_err();
            assert_eq!(message(error), format!("{key} must be a non-empty string"));
        }
    }

    #[test]
    fn a_missing_or_mistyped_integer_is_an_error() {
        let p = params(&json!({ "text": "7", "null": null, "frac": 7.8, "neg_frac": -1.2 }));
        for key in ["absent", "text", "null", "frac", "neg_frac"] {
            let error = Args(&p).require_int(key).unwrap_err();
            assert_eq!(message(error), format!("{key} must be an integer"));
        }
        assert_eq!(Args(&p).int("frac"), None);
        assert_eq!(Args(&p).int("neg_frac"), None);
    }

    #[test]
    fn negative_element_index_misses_element_zero() {
        let mut numbers = crate::numbers::Numbers::default();
        assert_eq!(numbers.renumber(vec!["first", "second"]), vec![0, 1]);
        assert_eq!(
            crate::control::agent::elements::lookup_numbered(&numbers, 0),
            (Some("first"), true)
        );
        assert_eq!(
            crate::control::agent::elements::lookup_numbered(&numbers, -1),
            (None, false)
        );
        assert_eq!(
            crate::control::agent::elements::lookup_numbered(&numbers, i64::MIN),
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
