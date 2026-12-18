use super::events::{press_point, remote_point};
use super::ime_bridge::caret_on_image;
use super::release::{
    DroppedKey, ReleasePlan, apply_layout_plan, apply_show_plan, cancel,
    plan_release_after_takeover,
};
use super::{Down, State};
use crate::mac::click_diagnostics as diagnostics;
use crate::mac::click_diagnostics::{Click, Event as ClickEvent, Phase};
use agent_screen_model::viewer_gesture::{Cancel, Picture, ViewerGesture};
use parking_lot::Mutex;
use std::sync::Arc;

mod click_diagnostics_tests {
    use super::*;
    use crate::model::Rect;
    use serde_json::json;

    const CONTENT: [f64; 4] = [20.0, 60.0, 640.0, 450.0];

    fn metadata(point: (f64, f64), bounds: Option<Rect>, global: Option<(f64, f64)>) -> ClickEvent {
        ClickEvent::Mapping {
            display: 66,
            window_frame: [10.0, 20.0, 680.0, 530.0],
            frame_pixels: Some([1280, 900]),
            content: CONTENT,
            view_height: 530.0,
            point: [point.0, point.1],
            display_bounds: bounds,
            global,
        }
    }

    #[test]
    #[expect(clippy::float_cmp, reason = "exact float equality in geometry test")]
    fn a_caret_on_the_display_lands_on_its_image() {
        // A 1280x900 display shown at half size, 20 pt in and 60 pt down.
        let display = Rect::new(4288.0, -2340.0, 1280.0, 900.0);
        let image = [20.0, 60.0, 640.0, 450.0];
        let caret = Rect::new(4288.0 + 100.0, -2340.0 + 200.0, 2.0, 20.0);
        assert_eq!(
            caret_on_image(caret, display, image),
            [70.0, 160.0, 1.0, 10.0]
        );
    }

    #[test]
    fn real_mapping_and_stamp_coordinates_remain_correlated() {
        let point = (438.0, 215.5);
        let display = Rect::new(4288.0, -2340.0, 1280.0, 900.0);
        let mut mapped = None;
        let rows = diagnostics::tests::capture(|| {
            diagnostics::within(Click::when(true), Phase::Down, || {
                mapped = remote_point(
                    point,
                    530.0,
                    CONTENT,
                    false,
                    || display,
                    |b, g| metadata(point, b, g),
                );
            });
        });
        let global = mapped.unwrap();
        let modal = Rect::new(4680.0, -1981.0, 497.0, 182.0);
        let local = diagnostics::local_point(global, Some(modal));
        assert!((global.0 - 5_123.346_875).abs() < 0.000_001);
        assert!((global.1 + 1_831.565_555_555_556).abs() < 0.000_001);
        assert!(Rect::new(5090.0, -1844.0, 68.0, 26.0).contains(global));
        assert_eq!((local.0 + modal.x, local.1 + modal.y), global);
        assert_eq!(rows[0]["global"], json!([global.0, global.1]));
        assert_eq!(rows[0]["content"], json!(CONTENT));
        assert_eq!(rows[0]["accepted"], true);
    }

    #[test]
    fn rejected_mapping_keeps_the_click_id_without_a_bounds_query() {
        let click = Click::when(true);
        let point = (0.0, 600.0);
        let picture = Picture {
            window: 7,
            display: 66,
            height: 530.,
            content: CONTENT,
            bounds: Rect::new(10., 20., 1280., 900.),
        };
        let rows = diagnostics::tests::capture(|| {
            diagnostics::within(click, Phase::Down, || {
                assert!(
                    press_point(
                        picture,
                        point,
                        false,
                        || panic!("rejected point queried CG bounds"),
                        |b, g| metadata(point, b, g)
                    )
                    .is_none()
                );
            });
            diagnostics::within(click, Phase::Up, || {
                assert!(
                    press_point(
                        picture,
                        point,
                        true,
                        || Rect::new(4288.0, -2340.0, 1280.0, 900.0),
                        |b, g| metadata(point, b, g)
                    )
                    .is_some()
                );
            });
        });
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["click"], rows[1]["click"]);
        assert_eq!(rows[0]["accepted"], false);
        assert_eq!(rows[0]["point"], json!([0.0, 600.0]));
        assert_eq!(rows[0]["content"], json!(CONTENT));
        assert!(rows[0]["global"].is_null());
        assert!(rows[0]["display_bounds"].is_null());
        assert_eq!(rows[1]["global"], json!([4288.0, -2340.0]));
    }

    #[test]
    fn disabled_mapping_does_not_collect_metadata_or_change_query_order() {
        let point = (438.0, 215.5);
        let queries = std::cell::Cell::new(0);
        let rows = diagnostics::tests::capture(|| {
            diagnostics::within(Click::when(false), Phase::Down, || {
                assert!(
                    remote_point(
                        point,
                        530.0,
                        CONTENT,
                        false,
                        || {
                            queries.set(queries.get() + 1);
                            Rect::new(0.0, 0.0, 1280.0, 900.0)
                        },
                        |_, _| panic!("disabled metadata collected")
                    )
                    .is_some()
                );
            });
        });
        assert_eq!(queries.get(), 1);
        assert!(rows.is_empty());
    }
}

mod held_release_tests {
    use super::*;

    type FakeForwarder = u32;
    fn held(button: i64, at: (f64, f64)) -> Arc<Mutex<ViewerGesture>> {
        held_on(10, button, at)
    }
    fn held_on(display: u32, button: i64, at: (f64, f64)) -> Arc<Mutex<ViewerGesture>> {
        let mut g = ViewerGesture::default();
        g.layout(
            Some(Picture {
                window: 7,
                display,
                height: 500.,
                content: [0., 0., 500., 500.],
                bounds: crate::model::Rect::new(0., 0., 501., 501.),
            }),
            false,
        );
        let a = g
            .capture(button, (20., 20.), Some((g.snapshot().unwrap(), (0., 0.))))
            .unwrap();
        g.down(a, (at.0, 500. - at.1)).unwrap();
        Arc::new(Mutex::new(g))
    }

    #[test]
    fn switching_displays_releases_held_mouse_and_preserves_repeat_and_modifier_cleanup() {
        let mut s: State<FakeForwarder> = State::default();
        let _ = apply_show_plan(&mut s, Some((10, 100)), &[]);
        s.gesture = held(0, (240., 310.));
        // Key 49 was sent Raw earlier; a queued repeat KeyDown must NOT delete
        // Down::Raw before release_downs runs. Key 50 was also sent Raw and has
        // a queued KeyUp with flags; key 56 has a queued FlagsChanged.
        s.downs.insert(49, Down::Raw);
        s.downs.insert(50, Down::Raw);
        let dropped = [
            DroppedKey::KeyDown(49),
            DroppedKey::KeyDown(51),
            DroppedKey::KeyUp(50, 0x20000),
            DroppedKey::FlagsChanged(56),
        ];

        let plan = apply_show_plan(&mut s, Some((20, 200)), &dropped);

        assert!(plan.release.is_some());
        let (forwarder, up, _) = plan.release.expect("planned mouse_up");
        assert_eq!((forwarder, up.button, up.at), (100, 0, (240.0, 310.0)));
        assert!(plan.key_ups.contains(&(10, 100, 49, 0)));
        assert!(plan.key_ups.contains(&(10, 100, 50, 0x20000)));
        assert!(!plan.key_ups.iter().any(|(_, _, code, _)| *code == 51));
        assert_eq!(plan.flags_changed, Some((100, 56)));
        assert_eq!(s.display, Some((20, 200)));
        assert!(s.gesture.lock().held().is_none());
        assert_eq!(s.downs.get(&49), Some(&Down::UpSent));
        assert_eq!(s.downs.get(&50), None);
        assert_eq!(s.downs.get(&51), Some(&Down::Kept));
    }

    #[test]
    fn closing_viewer_releases_held_mouse_and_keys() {
        let mut s: State<FakeForwarder> = State {
            display: Some((10, 100)),
            gesture: held(1, (55.0, 88.0)),
            ..Default::default()
        };
        s.downs.insert(12, Down::Raw);

        let plan = apply_show_plan(&mut s, None, &[]);

        assert!(plan.release.is_some());
        let (forwarder, up, _) = plan.release.expect("planned mouse_up");
        assert_eq!((forwarder, up.button, up.at), (100, 1, (55.0, 88.0)));
        assert_eq!(plan.key_ups, vec![(10, 100, 12, 0)]);
        assert!(s.gesture.lock().held().is_none());
        assert!(s.display.is_none());
    }

    #[test]
    fn reshowing_same_display_releases_held_mouse_and_clears_takeover_watch() {
        let mut s: State<FakeForwarder> = State {
            display: Some((10, 100)),
            gesture: held(0, (12.0, 34.0)),
            reported: Some((10, true)),
            ..Default::default()
        };

        let plan = apply_show_plan(&mut s, Some((10, 101)), &[]);

        assert!(plan.release.is_some());
        let (forwarder, up, _) = plan.release.expect("planned mouse_up");
        assert_eq!((forwarder, up.button, up.at), (100, 0, (12.0, 34.0)));
        assert_eq!(plan.notify.map(|(_, d, held)| (d, held)), Some((10, false)));
        assert!(plan.key_ups.is_empty());
        assert_eq!(s.display, Some((10, 101)));
        assert!(s.gesture.lock().held().is_none());

        // Even without a tracked `pressed` button, a cached `reported = true`
        // clears on same-display reshow so Takeover watch never stays held.
        s.reported = Some((10, true));
        let plan2 = apply_show_plan(&mut s, Some((10, 102)), &[]);
        assert!(plan2.release.is_none());
        assert_eq!(
            plan2.notify.map(|(_, d, held)| (d, held)),
            Some((10, false))
        );
    }

    #[test]
    fn modal_sheet_blocking_releases_held_mouse_and_keys_once_and_notifies() {
        let mut s: State<FakeForwarder> = State {
            display: Some((10, 100)),
            gesture: held(2, (300.0, 400.0)),
            ..Default::default()
        };
        s.downs.insert(0, Down::Raw);

        let (newly_blocked, plan) =
            apply_layout_plan(&mut s, Some([0.0, 0.0, 640.0, 400.0]), true, None, &[]);
        assert!(newly_blocked && plan.release.is_some());
        let (forwarder, up, _) = plan.release.expect("planned mouse_up");
        assert_eq!((forwarder, up.button, up.at), (100, 2, (300.0, 400.0)));
        assert_eq!(plan.key_ups, vec![(10, 100, 0, 0)]);
        assert_eq!(plan.notify.map(|(_, d, held)| (d, held)), Some((10, false)));

        // Repeated blocked paints and unblocking emit no duplicate releases.
        let (newly_blocked2, plan2) =
            apply_layout_plan(&mut s, Some([0.0, 0.0, 640.0, 400.0]), true, None, &[]);
        assert!(!newly_blocked2 && plan2.release.is_none());

        let (newly_blocked3, plan3) =
            apply_layout_plan(&mut s, Some([0.0, 0.0, 640.0, 400.0]), false, None, &[]);
        assert!(!newly_blocked3 && plan3.release.is_none());
        assert!(s.gesture.lock().held().is_none());
    }

    #[test]
    fn takeover_end_cleanup_checks_display_id_and_releases_mouse_and_keys() {
        let mut s: State<FakeForwarder> = State {
            display: Some((20, 200)),
            gesture: held_on(20, 0, (75., 90.)),
            reported: Some((20, true)),
            ..Default::default()
        };
        s.downs.insert(36, Down::Raw);

        let t = |ns| agent_screen_model::viewer_gesture::Stamp(std::time::Duration::from_nanos(ns));
        let (drag, bounds) = {
            let mut g = s.gesture.lock();
            g.sample(
                agent_screen_model::viewer_gesture::PointerInput::LeftDrag((5., 0.)),
                t(10),
                agent_screen_model::viewer_gesture::TapPoint::Raw((80., 90.)),
            );
            let a = g.follow(0, false).unwrap();
            let drag = g.motion(a, a.local((80., 90.)), false).unwrap();
            (drag, a.picture.bounds)
        };
        // A stale retry must not schedule even a pointer cancellation.
        assert!(plan_release_after_takeover(&mut s, 10).is_none());
        assert!(s.gesture.lock().live(drag.token));
        assert_eq!(
            s.gesture.lock().check_placement(drag, bounds, t(11)),
            Err("drag")
        );
        assert_eq!(s.gesture.lock().held(), Some(0));

        // Matching display 20 releases both mouse and keys and clears held watch.
        let plan = plan_release_after_takeover(&mut s, 20).unwrap();
        assert!(!s.gesture.lock().live(drag.token));
        assert_eq!(
            s.gesture.lock().check_placement(drag, bounds, t(12)),
            Err("tracking_interrupted")
        );
        assert!(plan.release.is_some());
        let (forwarder, up, _) = plan.release.expect("planned mouse_up");
        assert_eq!((forwarder, up.button, up.at), (200, 0, (80.0, 90.0)));
        assert_eq!(plan.key_ups, vec![(20, 200, 36, 0)]);
        assert_eq!(plan.notify.map(|(_, d, held)| (d, held)), Some((20, false)));
        assert!(s.gesture.lock().held().is_none());
    }

    #[test]
    fn fallback_global_mouse_up_ignores_mismatched_button_and_auxiliary_numbers() {
        let mut s: State<FakeForwarder> = State {
            display: Some((10, 100)),
            gesture: held(2, (50.0, 60.0)),
            reported: Some((10, true)),
            ..Default::default()
        };

        // An unrelated right mouse-up or auxiliary button 4 (number 3) leaves
        // the middle-button (number 2) drag intact.
        for unrelated in [1, 3] {
            let mut plan = ReleasePlan::default();
            cancel(&mut s, true, Cancel::Missed(unrelated), &mut plan);

            assert!(plan.release.is_none());
            assert!(plan.notify.is_none());
            assert_eq!(s.gesture.lock().held(), Some(2));
        }

        // The matching middle-button (number 2) up releases the drag and clears
        // Takeover held watch while targeting only button 2 for menu cleanup.
        let mut plan_mid = ReleasePlan::default();
        cancel(&mut s, true, Cancel::Missed(2), &mut plan_mid);
        assert!(plan_mid.release.is_some());
        assert_eq!(
            plan_mid.notify.map(|(_, d, held)| (d, held)),
            Some((10, false))
        );

        assert!(s.gesture.lock().held().is_none());
    }

    #[test]
    fn releasing_without_held_button_emits_nothing() {
        let mut s: State<FakeForwarder> = State {
            display: Some((10, 100)),
            ..Default::default()
        };

        let (newly_blocked, plan) = apply_layout_plan(&mut s, None, true, None, &[]);
        assert!(newly_blocked && plan.release.is_none());

        let plan_switch = apply_show_plan(&mut s, Some((20, 200)), &[]);
        assert!(plan_switch.release.is_none());

        let plan_close = apply_show_plan(&mut s, None, &[]);
        assert!(plan_close.release.is_none());
        assert!(
            plan.key_ups.is_empty()
                && plan_switch.key_ups.is_empty()
                && plan_close.key_ups.is_empty()
        );
        assert!(
            plan.notify.is_none() && plan_switch.notify.is_none() && plan_close.notify.is_none()
        );
    }
}
