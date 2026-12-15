use super::MENU;
use super::events::remote_point;
use super::ime_bridge::caret_on_image;
use super::private_tap::{PrivateTapGate, clear_menu_press_matching};
use super::release::{
    DroppedKey, MenuClear, ReleasePlan, apply_layout_plan, apply_show_plan,
    plan_release_after_takeover, plan_release_mouse_matching,
};
use super::{Down, PressedButton, State};
use crate::mac::click_diagnostics as diagnostics;
use crate::mac::click_diagnostics::{Click, Event as ClickEvent, Phase};
use crate::mac::input::Button;
use std::time::Instant;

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
        let rows = diagnostics::tests::capture(|| {
            diagnostics::within(click, Phase::Down, || {
                assert!(
                    remote_point(
                        point,
                        530.0,
                        CONTENT,
                        false,
                        || panic!("rejected point queried CG bounds"),
                        |b, g| metadata(point, b, g)
                    )
                    .is_none()
                );
            });
            diagnostics::within(click, Phase::Up, || {
                assert!(
                    remote_point(
                        point,
                        530.0,
                        CONTENT,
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

    #[test]
    fn switching_aspect_ratios_waits_for_the_new_displays_paint() {
        let mut s: State<FakeForwarder> = State::default();
        let _ = apply_show_plan(&mut s, Some((10, 100)), &[]);
        let wide = [0.0, 90.0, 640.0, 360.0];
        let _ = apply_layout_plan(&mut s, Some(wide), false, Some([1600, 900]), &[]);
        let _ = apply_show_plan(&mut s, Some((10, 101)), &[]);
        assert_eq!(s.content, Some(wide));
        let _ = apply_show_plan(&mut s, Some((20, 200)), &[]);
        assert_eq!(s.content, None);
        assert_eq!(s.frame_pixels, None);
        assert!(!s.layout_matches(10), "deferred paint for A");
        assert!(s.layout_matches(20));
        let tall = [185.0, 0.0, 270.0, 540.0];
        let _ = apply_layout_plan(&mut s, Some(tall), false, Some([600, 1200]), &[]);
        assert_eq!(s.content, Some(tall));
    }

    #[test]
    fn switching_displays_releases_held_mouse_and_preserves_repeat_and_modifier_cleanup() {
        let mut s: State<FakeForwarder> = State::default();
        let _ = apply_show_plan(&mut s, Some((10, 100)), &[]);
        s.pressed = Some(PressedButton::LEFT);
        s.last_remote = Some((240.0, 310.0));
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

        assert!(plan.had_mouse);
        let up = plan.mouse_up.expect("planned mouse_up");
        assert_eq!(
            (up.display, up.forwarder, up.button, up.at),
            (10, 100, Button::Left, (240.0, 310.0))
        );
        assert!(plan.key_ups.contains(&(10, 100, 49, 0)));
        assert!(plan.key_ups.contains(&(10, 100, 50, 0x20000)));
        assert!(!plan.key_ups.iter().any(|(_, _, code, _)| *code == 51));
        assert_eq!(plan.flags_changed, Some((100, 56)));
        assert_eq!(s.display, Some((20, 200)));
        assert!(s.pressed.is_none());
        assert!(s.last_remote.is_none());
        assert_eq!(s.downs.get(&49), Some(&Down::UpSent));
        assert_eq!(s.downs.get(&50), None);
        assert_eq!(s.downs.get(&51), Some(&Down::Kept));
    }

    #[test]
    fn closing_viewer_releases_held_mouse_and_keys() {
        let mut s: State<FakeForwarder> = State {
            display: Some((10, 100)),
            pressed: Some(PressedButton::RIGHT),
            last_remote: Some((55.0, 88.0)),
            ..Default::default()
        };
        s.downs.insert(12, Down::Raw);

        let plan = apply_show_plan(&mut s, None, &[]);

        assert!(plan.had_mouse);
        let up = plan.mouse_up.expect("planned mouse_up");
        assert_eq!(
            (up.display, up.forwarder, up.button, up.at),
            (10, 100, Button::Right, (55.0, 88.0))
        );
        assert_eq!(plan.key_ups, vec![(10, 100, 12, 0)]);
        assert!(s.pressed.is_none());
        assert!(s.display.is_none());
    }

    #[test]
    fn reshowing_same_display_releases_held_mouse_and_clears_takeover_watch() {
        let mut s: State<FakeForwarder> = State {
            display: Some((10, 100)),
            pressed: Some(PressedButton::LEFT),
            last_remote: Some((12.0, 34.0)),
            reported: Some((10, true, Instant::now())),
            ..Default::default()
        };

        let plan = apply_show_plan(&mut s, Some((10, 101)), &[]);

        assert!(plan.had_mouse);
        let up = plan.mouse_up.expect("planned mouse_up");
        assert_eq!(
            (up.display, up.forwarder, up.button, up.at),
            (10, 100, Button::Left, (12.0, 34.0))
        );
        assert_eq!(plan.notify, Some((10, false)));
        assert!(plan.key_ups.is_empty());
        assert_eq!(s.display, Some((10, 101)));
        assert!(s.pressed.is_none());

        // Even without a tracked `pressed` button, a cached `reported = true`
        // clears on same-display reshow so Takeover watch never stays held.
        s.reported = Some((10, true, Instant::now()));
        let plan2 = apply_show_plan(&mut s, Some((10, 102)), &[]);
        assert!(!plan2.had_mouse);
        assert_eq!(plan2.notify, Some((10, false)));
    }

    #[test]
    fn modal_sheet_blocking_releases_held_mouse_and_keys_once_and_notifies() {
        let mut s: State<FakeForwarder> = State {
            display: Some((10, 100)),
            pressed: Some(PressedButton::other(2)),
            last_remote: Some((300.0, 400.0)),
            ..Default::default()
        };
        s.downs.insert(0, Down::Raw);

        let (newly_blocked, plan) =
            apply_layout_plan(&mut s, Some([0.0, 0.0, 640.0, 400.0]), true, None, &[]);
        assert!(newly_blocked && plan.had_mouse);
        let up = plan.mouse_up.expect("planned mouse_up");
        assert_eq!(
            (up.display, up.forwarder, up.button, up.at),
            (10, 100, Button::Middle, (300.0, 400.0))
        );
        assert_eq!(plan.key_ups, vec![(10, 100, 0, 0)]);
        assert_eq!(plan.notify, Some((10, false)));

        // Repeated blocked paints and unblocking emit no duplicate releases.
        let (newly_blocked2, plan2) =
            apply_layout_plan(&mut s, Some([0.0, 0.0, 640.0, 400.0]), true, None, &[]);
        assert!(!newly_blocked2 && !plan2.had_mouse && plan2.mouse_up.is_none());

        let (newly_blocked3, plan3) =
            apply_layout_plan(&mut s, Some([0.0, 0.0, 640.0, 400.0]), false, None, &[]);
        assert!(!newly_blocked3 && !plan3.had_mouse && plan3.mouse_up.is_none());
        assert!(s.pressed.is_none());
        assert!(s.last_remote.is_none());
    }

    #[test]
    fn takeover_end_cleanup_checks_display_id_and_releases_mouse_and_keys() {
        let mut s: State<FakeForwarder> = State {
            display: Some((20, 200)),
            pressed: Some(PressedButton::LEFT),
            last_remote: Some((80.0, 90.0)),
            reported: Some((20, true, Instant::now())),
            ..Default::default()
        };
        s.downs.insert(36, Down::Raw);

        // Retry for a previous display 10 must NOT touch display 20.
        let stale = plan_release_after_takeover(&mut s, 10);
        assert!(!stale.had_mouse);
        assert!(stale.mouse_up.is_none());
        assert!(stale.key_ups.is_empty());
        assert_eq!(s.pressed, Some(PressedButton::LEFT));

        // Matching display 20 releases both mouse and keys and clears held watch.
        let plan = plan_release_after_takeover(&mut s, 20);
        assert!(plan.had_mouse);
        let up = plan.mouse_up.expect("planned mouse_up");
        assert_eq!(
            (up.display, up.forwarder, up.button, up.at),
            (20, 200, Button::Left, (80.0, 90.0))
        );
        assert_eq!(plan.key_ups, vec![(20, 200, 36, 0)]);
        assert_eq!(plan.notify, Some((20, false)));
        assert!(s.pressed.is_none());
    }

    #[test]
    fn private_tap_gate_rejects_stale_downs_and_releases_after_epoch_bump() {
        let mut gate = PrivateTapGate::new();
        gate.publish(Some((1, [0.0, 0.0, 400.0, 300.0])), false);
        let ep1 = gate.on_tap_down(0, 1, 1).expect("down accepted in epoch 1");
        assert_eq!(ep1, 1);

        // Atomic publish + bump clears held buttons and updates picture in one step.
        gate.publish(None, true);
        let ep2 = gate.epoch;
        assert_ne!(ep2, ep1);
        // Queued down or late release from epoch 1 is rejected on main thread.
        assert!(!gate.accept_taken(ep1));
        // Even with the new epoch, no hit is accepted when picture is cleared.
        assert_eq!(gate.on_tap_down(0, 1, ep2), None);
        // Late drag/up on tap thread for epoch 1 is ignored.
        assert_eq!(gate.on_tap_follow(0, 1, false), None);
        assert_eq!(gate.on_tap_follow(0, 1, true), None);

        // A fresh Right press on display B in epoch 2 succeeds and is unaffected.
        gate.publish(Some((1, [0.0, 0.0, 400.0, 300.0])), false);
        let ep_right = gate.on_tap_down(1, 2, ep2).expect("right press in epoch 2");
        assert_eq!(ep_right, ep2);
        assert!(gate.accept_taken(ep_right));

        // Tap disable clears held bits and returns the new epoch for lost-press cleanup.
        let lost_ep = gate
            .on_tap_disabled()
            .expect("held press triggers lost release");
        assert!(!gate.accept_taken(ep_right));
        assert_eq!(gate.on_tap_disabled(), None);
        assert_eq!(gate.epoch, lost_ep);
    }

    #[test]
    fn fallback_global_mouse_up_ignores_mismatched_button_and_auxiliary_numbers() {
        let mut s: State<FakeForwarder> = State {
            display: Some((10, 100)),
            pressed: Some(PressedButton::other(2)),
            last_remote: Some((50.0, 60.0)),
            reported: Some((10, true, Instant::now())),
            ..Default::default()
        };

        // An unrelated right mouse-up or auxiliary button 4 (number 3) leaves
        // the middle-button (number 2) drag intact.
        for unrelated in [PressedButton::RIGHT, PressedButton::other(3)] {
            let mut plan = ReleasePlan::default();
            plan_release_mouse_matching(&mut s, true, Some(unrelated), &mut plan);
            assert!(!plan.had_mouse);
            assert!(plan.mouse_up.is_none());
            assert!(plan.notify.is_none());
            assert!(plan.clear_menu.is_none());
            assert_eq!(s.pressed, Some(PressedButton::other(2)));
        }

        // The matching middle-button (number 2) up releases the drag and clears
        // Takeover held watch while targeting only button 2 for menu cleanup.
        let mut plan_mid = ReleasePlan::default();
        plan_release_mouse_matching(&mut s, true, Some(PressedButton::other(2)), &mut plan_mid);
        assert!(plan_mid.had_mouse);
        assert_eq!(plan_mid.notify, Some((10, false)));
        assert_eq!(
            plan_mid.clear_menu,
            Some(MenuClear::Only(PressedButton::other(2)))
        );
        assert!(s.pressed.is_none());
    }

    #[test]
    fn outside_release_clears_matching_menu_press_while_another_button_drags() {
        use agent_screen_model::viewer_press::{MenuPress, MenuTake, Phase};
        // Give menu dismissed with middle (2), while Viewer holds a right drag (1).
        MENU.with(|m| {
            let mut menu = MenuPress::default();
            menu.set_open(true);
            assert_eq!(menu.take(Phase::Down, 2, || true), MenuTake::Close);
            m.set(menu);
        });
        let mut s: State<FakeForwarder> = State {
            display: Some((10, 100)),
            pressed: Some(PressedButton::RIGHT),
            last_remote: Some((50.0, 60.0)),
            ..Default::default()
        };

        // Releasing button 4 (3) touches neither Viewer right drag nor middle menu press.
        let mut plan_aux = ReleasePlan::default();
        plan_release_mouse_matching(&mut s, true, Some(PressedButton::other(3)), &mut plan_aux);
        assert!(!plan_aux.had_mouse);
        clear_menu_press_matching(Some(PressedButton::other(3)));
        assert_eq!(s.pressed, Some(PressedButton::RIGHT));
        MENU.with(|m| {
            let mut menu = m.get();
            assert_eq!(menu.take(Phase::Drag, 2, || true), MenuTake::Swallow);
        });

        // Releasing middle (2) leaves Viewer right drag intact AND clears middle menu press.
        let mut plan_mid = ReleasePlan::default();
        plan_release_mouse_matching(&mut s, true, Some(PressedButton::other(2)), &mut plan_mid);
        assert!(!plan_mid.had_mouse);
        clear_menu_press_matching(Some(PressedButton::other(2)));
        assert_eq!(s.pressed, Some(PressedButton::RIGHT));
        MENU.with(|m| {
            let mut menu = m.get();
            assert_eq!(menu.take(Phase::Drag, 2, || true), MenuTake::Pass);
            m.set(MenuPress::default());
        });
    }

    #[test]
    fn releasing_without_held_button_emits_nothing() {
        let mut s: State<FakeForwarder> = State {
            display: Some((10, 100)),
            ..Default::default()
        };

        let (newly_blocked, plan) = apply_layout_plan(&mut s, None, true, None, &[]);
        assert!(newly_blocked && !plan.had_mouse && plan.mouse_up.is_none());

        let plan_switch = apply_show_plan(&mut s, Some((20, 200)), &[]);
        assert!(!plan_switch.had_mouse && plan_switch.mouse_up.is_none());

        let plan_close = apply_show_plan(&mut s, None, &[]);
        assert!(!plan_close.had_mouse && plan_close.mouse_up.is_none());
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
