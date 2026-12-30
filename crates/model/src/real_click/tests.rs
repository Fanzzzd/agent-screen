use super::*;

#[test]
fn an_activation_move_between_ax_writes_is_repaired_before_the_target_is_checked() {
    let home = Rect::new(1710.0, 984.0, 500.0, 400.0);
    let moved = std::cell::Cell::new(false);
    let checked = std::cell::Cell::new(0);
    let checks = ForwardChecks {
        aerospace: true,
        loan_ok: &|| Ok(()),
        target_ok: &|| {
            checked.set(checked.get() + 1);
            if moved.get() {
                Err("the window geometry changed")
            } else {
                Ok(())
            }
        },
        live: &|| Ok(()),
    };
    let now = Duration::ZERO;
    assert_eq!(checks.activation_ok(), Ok(()));
    moved.set(true);
    assert_eq!(checks.activation_ok(), Ok(()));
    assert_eq!(
        checks.settle(|| Some(home), now, now),
        Ok(SettleStep::PutBack(home))
    );
    assert_eq!(checked.get(), 0);
    moved.set(false);
    // Transient target error while still settling does not abort before TOUCHING/SETTLED.
    assert_eq!(checks.settle(|| None, TOUCHING, now), Ok(SettleStep::Wait));
    assert_eq!(checked.get(), 0);
    assert_eq!(
        checks.settle(|| None, TOUCHING, SETTLED),
        Ok(SettleStep::Ready)
    );
    assert_eq!(checked.get(), 1);
}

#[test]
fn a_move_between_bounds_read_and_target_check_retriggers_put_back() {
    let home = Rect::new(1710.0, 984.0, 500.0, 400.0);
    let moved = std::cell::Cell::new(false);
    let checks = ForwardChecks {
        aerospace: true,
        loan_ok: &|| Ok(()),
        target_ok: &|| {
            moved.set(true);
            Err("no window was found at the click point")
        },
        live: &|| Ok(()),
    };
    assert_eq!(
        checks.settle(|| moved.get().then_some(home), TOUCHING, SETTLED),
        Ok(SettleStep::PutBack(home))
    );
}

#[test]
fn a_stopped_loan_never_puts_a_window_back() {
    let home = Rect::new(10.0, 10.0, 40.0, 40.0);
    for why in [
        "the loan was cancelled",
        "the user touched the mouse",
        "the observer stopped",
        "the display geometry changed",
    ] {
        let checks = ForwardChecks {
            aerospace: true,
            loan_ok: &|| Err(why),
            target_ok: &|| Err("the window geometry changed"),
            live: &|| Ok(()),
        };
        assert_eq!(checks.activation_ok(), Err(why));
        assert_eq!(
            checks.settle(|| Some(home), Duration::ZERO, Duration::ZERO),
            Err(why)
        );
        assert_eq!(
            checks.settle(|| None, Duration::ZERO, Duration::ZERO),
            Err(why)
        );
    }
}

#[test]
fn a_loan_that_ends_during_a_check_writes_nothing() {
    let home = Rect::new(10.0, 10.0, 40.0, 40.0);
    let ended = std::cell::Cell::new(false);
    let slow = || {
        ended.set(true);
        Ok(())
    };
    let gone = Err("the loan was cancelled");
    for aerospace in [true, false] {
        let checks = ForwardChecks {
            aerospace,
            loan_ok: &slow,
            target_ok: &slow,
            live: &|| if ended.get() { gone } else { Ok(()) },
        };
        ended.set(false);
        assert_eq!(checks.activation_ok(), gone);
        if aerospace {
            ended.set(false);
            assert_eq!(
                checks.settle(|| Some(home), Duration::ZERO, Duration::ZERO),
                Err("the loan was cancelled")
            );
        }
    }
}

#[test]
fn only_an_aerospace_move_can_defer_the_target_check_and_only_until_the_deadline() {
    let home = Rect::new(10.0, 10.0, 40.0, 40.0);
    let now = Duration::ZERO;
    let mut checks = ForwardChecks {
        aerospace: false,
        loan_ok: &|| Ok(()),
        target_ok: &|| Err("the window geometry changed"),
        live: &|| Ok(()),
    };
    assert_eq!(checks.activation_ok(), Err("the window geometry changed"));
    assert_eq!(
        checks.settle(|| Some(home), now, now),
        Err("the window geometry changed")
    );
    checks.aerospace = true;
    checks.target_ok = &|| Err("the menu closed or moved");
    assert_eq!(checks.settle(|| None, now, now), Ok(SettleStep::Wait));
    assert_eq!(
        checks.settle(|| None, TOUCHING, SETTLED),
        Err("the menu closed or moved")
    );
    assert_eq!(
        checks.settle(|| Some(home), SETTLE_LIMIT + Duration::from_millis(1), now),
        Err("a window manager kept moving the window off the Agent Display")
    );
}

#[test]
fn a_search_popup_cannot_replace_the_chat_window_even_in_the_same_process() {
    let chat = WindowTarget {
        pid: 7,
        window_id: 1,
    };
    let popup = WindowTarget {
        window_id: 2,
        ..chat
    };
    assert_eq!(check_host(chat, chat), Ok(()));
    let reason = check_host(chat, popup).expect_err("covered row");
    assert!(reason.contains("same app") && reason.contains("clear the search field"));
    assert!(
        check_host(chat, WindowTarget { pid: 8, ..popup })
            .is_err_and(|why| why.contains("another app"))
    );
}

#[test]
fn an_app_that_stays_behind_after_axfrontmost_is_activated_once_then_given_up() {
    use std::time::Duration;
    let ms = Duration::from_millis;
    assert_eq!(forward_step(ms(0), false), ForwardStep::Wait);
    assert_eq!(forward_step(ms(200), false), ForwardStep::Wait);
    assert_eq!(forward_step(ms(201), false), ForwardStep::Activate);
    // Even a late first check activates before giving up: the write
    // alone never fails the loan.
    assert_eq!(forward_step(ms(5000), false), ForwardStep::Activate);
    assert_eq!(forward_step(ms(201), true), ForwardStep::Wait);
    assert_eq!(forward_step(ms(1200), true), ForwardStep::Wait);
    assert_eq!(forward_step(ms(1201), true), ForwardStep::GiveUp);
}

#[test]
fn left_and_right_clicks_take_real_input() {
    for action in [
        "left_click",
        "right_click",
        "middle_click",
        "double_click",
        "triple_click",
    ] {
        assert!(Click::of_action(action).is_some(), "{action}");
    }
    for action in ["left_click", "double_click", "triple_click"] {
        assert!(takes_real_input(action), "{action}");
    }
    assert!(takes_real_input("right_click"));
    assert!(!takes_real_input("middle_click"));
    assert!(takes_real_input("left_click_drag"));
    assert!(takes_real_input("left_mouse_down"));
    for action in ["scroll", "type", "key", "mouse_move", "left_mouse_up"] {
        assert!(!takes_real_input(action), "{action}");
    }
}

#[test]
fn actions_map_to_their_button_and_count() {
    let of = |a| Click::of_action(a).map(|c| (c.button, c.count));
    assert_eq!(of("left_click"), Some((Button::Left, 1)));
    assert_eq!(of("right_click"), Some((Button::Right, 1)));
    assert_eq!(of("middle_click"), Some((Button::Middle, 1)));
    assert_eq!(of("double_click"), Some((Button::Left, 2)));
    assert_eq!(of("triple_click"), Some((Button::Left, 3)));
    assert_eq!(of("scroll"), None);
}

#[test]
fn only_one_to_three_presses_run() {
    assert!(Click::new(Button::Left, 0).is_none());
    assert!(Click::new(Button::Left, 4).is_none());
    assert!(Click::new(Button::Left, -1).is_none());
    assert!(Click::new(Button::Right, 1).is_some());
}

#[test]
fn a_double_click_moves_first_and_releases_each_press_before_the_next() {
    let click = Click::of_action("double_click").unwrap();
    assert_eq!(
        click.events(),
        [
            Event::Move,
            Event::Down(1),
            Event::Up(1),
            Event::Down(2),
            Event::Up(2)
        ]
    );
    let triple = Click::of_action("triple_click").unwrap().events();
    let mut held = None;
    for event in &triple[1..] {
        match *event {
            Event::Down(state) => {
                assert_eq!(held, None, "a press while another is held");
                held = Some(state);
            }
            Event::Up(state) => assert_eq!(held.take(), Some(state)),
            Event::Move => panic!("a move between presses"),
        }
    }
    assert_eq!(held, None, "the last press is released");
}

#[test]
fn verbs_name_the_button_and_count() {
    let verb = |a| Click::of_action(a).unwrap().verb();
    assert_eq!(verb("left_click"), Verb::Click);
    assert_eq!(verb("double_click"), Verb::DoubleClick);
    assert_eq!(verb("triple_click"), Verb::TripleClick);
    assert_eq!(verb("right_click"), Verb::RightClick);
    assert_eq!(verb("middle_click"), Verb::MiddleClick);
}

#[test]
fn the_same_click_has_the_same_token_and_another_does_not() {
    let click = Click::of_action("left_click").unwrap();
    let a = operation(7, (100.2, 200.4), click, 0);
    assert_eq!(a, operation(7, (99.8, 199.6), click, 0));
    assert_ne!(a, operation(8, (100.0, 200.0), click, 0));
    assert_ne!(a, operation(7, (100.0, 200.0), click, 8));
    let double = Click::of_action("double_click").unwrap();
    assert_ne!(a, operation(7, (100.0, 200.0), double, 0));
    let right = Click::of_action("right_click").unwrap();
    assert_ne!(a, operation(7, (100.0, 200.0), right, 0));
}

#[test]
fn a_click_stays_inside_its_display_and_window() {
    let display = Rect::new(3000.0, 0.0, 1280.0, 800.0);
    let window = Rect::new(3100.0, 100.0, 400.0, 300.0);
    assert!(contained((3300.0, 250.0), display, window));
    assert!(!contained((3050.0, 250.0), display, window));
    assert!(!contained((2900.0, 250.0), display, window));
    let spilling = Rect::new(2900.0, 100.0, 400.0, 300.0);
    assert!(!contained((2950.0, 250.0), display, spilling));
}

#[test]
fn the_card_shows_points_from_the_display_corner() {
    let display = Rect::new(3000.0, -200.0, 1280.0, 800.0);
    assert_eq!(display_point((3412.4, 30.6), display), (412, 231));
}

#[test]
fn titles_fit_one_line() {
    assert_eq!(short_title("  ", 10), None);
    assert_eq!(short_title(" Chats \n", 10), Some("Chats".into()));
    assert_eq!(
        short_title("A very long window title", 10),
        Some("A very lo…".into())
    );
    assert_eq!(short_title("企业微信", 10), Some("企业微信".into()));
}

#[test]
fn the_region_is_the_element_s_frame_inside_the_window() {
    let display = Rect::new(3000.0, -200.0, 1280.0, 800.0);
    let window = Rect::new(3100.0, -100.0, 900.0, 600.0);
    // A sidebar row.
    let row = Rect::new(3100.0, 0.0, 250.0, 64.0);
    assert_eq!(
        look_region((3200.0, 30.0), display, window, Some(row)),
        Rect::new(100.0, 200.0, 250.0, 64.0)
    );
    // A row reaching past the window is cut at its edge.
    let wide = Rect::new(3000.0, 0.0, 400.0, 64.0);
    assert_eq!(
        look_region((3200.0, 30.0), display, window, Some(wide)),
        Rect::new(100.0, 200.0, 300.0, 64.0)
    );
}

#[test]
fn without_a_usable_frame_a_band_surrounds_the_point() {
    let display = Rect::new(3000.0, -200.0, 1280.0, 800.0);
    let window = Rect::new(3100.0, -100.0, 900.0, 600.0);
    let band = Rect::new(450.0, 268.0, 300.0, 64.0);
    let at = (3600.0, 100.0);
    assert_eq!(look_region(at, display, window, None), band);
    // A whole pane, a frame elsewhere, a speck: the band.
    let pane = Rect::new(3400.0, -100.0, 600.0, 600.0);
    assert_eq!(look_region(at, display, window, Some(pane)), band);
    let elsewhere = Rect::new(3100.0, 0.0, 250.0, 64.0);
    assert_eq!(look_region(at, display, window, Some(elsewhere)), band);
    let speck = Rect::new(3598.0, 98.0, 4.0, 4.0);
    assert_eq!(look_region(at, display, window, Some(speck)), band);
    // Near the window's corner it slides inside rather than shrinking.
    assert_eq!(
        look_region((3105.0, 495.0), display, window, None),
        Rect::new(100.0, 636.0, 300.0, 64.0)
    );
    // A small window holds a smaller band.
    let small = Rect::new(3100.0, -100.0, 200.0, 40.0);
    assert_eq!(
        look_region((3200.0, -80.0), display, small, None),
        Rect::new(100.0, 100.0, 200.0, 40.0)
    );
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "a whole, positive pixel side"
)]
const LOOK_SIDE_PX: usize = LOOK_SIDE as usize;

fn band(width: usize, rgb: [u8; 3]) -> Vec<u8> {
    rgb.repeat(width * LOOK_SIDE_PX)
}

fn paint(
    samples: &mut [u8],
    width: usize,
    xs: std::ops::Range<usize>,
    ys: std::ops::Range<usize>,
    rgb: [u8; 3],
) {
    for y in ys {
        for x in xs.clone() {
            let i = (y * width + x) * 3;
            samples[i..i + 3].copy_from_slice(&rgb);
        }
    }
}

#[test]
fn a_caret_blink_looks_the_same_and_another_row_does_not() {
    let width = 250;
    let before = band(width, [240, 240, 240]);
    assert!(looks_same(&before, &before));
    // A 2 by 16 point caret appears.
    let mut caret = before.clone();
    paint(&mut caret, width, 30..32, 20..36, [20, 20, 20]);
    assert!(looks_same(&before, &caret));
    // A slightly different shade everywhere, as a hover tint.
    let tint: Vec<u8> = before.iter().map(|v| v - 20).collect();
    assert!(looks_same(&before, &tint));
    // A new time stamp and badge in the same row.
    let mut badge = before.clone();
    paint(&mut badge, width, 200..240, 8..20, [90, 90, 90]);
    paint(&mut badge, width, 220..240, 36..52, [250, 60, 50]);
    assert!(looks_same(&before, &badge));
    // Another chat: its avatar, name and preview where this one's were.
    let mut other = before.clone();
    paint(&mut other, width, 4..44, 10..50, [60, 60, 60]);
    paint(&mut other, width, 56..160, 12..24, [30, 30, 30]);
    paint(&mut other, width, 56..200, 36..46, [120, 120, 120]);
    assert!(!looks_same(&before, &other));
    assert_eq!(
        changed_samples(&before, &other).map(|c| c.1),
        Some(width * 64)
    );
    // Just past the limit, and at it.
    let limit = width * LOOK_SIDE_PX * LOOK_PERCENT / 100;
    let mut edge = before.clone();
    for v in edge.iter_mut().take((limit + 1) * 3) {
        *v = 0;
    }
    assert!(!looks_same(&before, &edge));
    edge[limit * 3..limit * 3 + 3].copy_from_slice(&[240, 240, 240]);
    assert!(looks_same(&before, &edge));
}

#[test]
fn red_and_green_of_the_same_luma_differ() {
    // System red and green: 26 luma levels apart, far apart in red.
    let red = band(64, [255, 59, 48]);
    let green = band(64, [52, 199, 89]);
    assert!(!looks_same(&red, &green));
}

#[test]
fn missing_or_mismatched_samples_never_match() {
    assert!(!looks_same(&[], &[]));
    assert!(!looks_same(&[1, 2, 3], &[1, 2]));
    assert!(!looks_same(&[1, 2, 3, 4], &[1, 2, 3, 4]));
}

/// A native list's hit element: a static text under a row, whose own
/// text isn't read, and the row's name.
fn text_in_row(name: &str) -> Option<Identity> {
    element_identity([
        Some("AXStaticText".into()),
        None,
        None,
        None,
        Some(name.into()),
    ])
}

#[test]
fn another_row_under_the_point_is_refused_but_an_unknown_one_is_not() {
    let a = text_in_row("张三丰");
    assert!(same_element(a.as_ref(), text_in_row("张三丰").as_ref()));
    // Same placeholder avatar, a shared name prefix: the row's name
    // still differs.
    assert!(!same_element(a.as_ref(), text_in_row("张三").as_ref()));
    // A hit test that timed out, on either side: the pixels decide.
    assert!(same_element(a.as_ref(), None));
    assert!(same_element(None, a.as_ref()));
    // A row name that timed out on one read compares the role alone.
    let unnamed = element_identity([Some("AXStaticText".into()), None, None, None, None]);
    assert!(same_element(a.as_ref(), unnamed.as_ref()));
    let image = element_identity([Some("AXImage".into()), None, None, None, None]);
    assert!(!same_element(a.as_ref(), image.as_ref()));
    assert_eq!(element_identity([None, None, None, None, None]), None);
}

#[test]
fn a_web_row_s_link_compares_its_name_not_its_badge() {
    let link = |title: &str, name: &str| {
        element_identity([
            Some("AXLink".into()),
            None,
            Some(title.into()),
            None,
            Some(name.into()),
        ])
    };
    let a = link("张三丰 3 unread 12:01", "张三丰");
    assert!(same_element(
        a.as_ref(),
        link("张三丰 4 unread 12:02", "张三丰").as_ref()
    ));
    assert!(!same_element(
        a.as_ref(),
        link("张三 1 unread", "张三").as_ref()
    ));
    // Without the row's name on both sides the title counts.
    let bare = |title: &str| {
        element_identity([Some("AXLink".into()), None, Some(title.into()), None, None])
    };
    assert!(!same_element(bare("a 3").as_ref(), bare("a 4").as_ref()));
}

#[test]
fn a_row_s_name_skips_times_days_and_counts() {
    let texts = |t: &[&str]| t.iter().map(ToString::to_string).collect::<Vec<_>>();
    // A name with a digit, before a preview without one.
    assert_eq!(
        item_name(&texts(&["项目组2024", "收到"])),
        Some("项目组2024")
    );
    assert_eq!(item_name(&texts(&["张三2", "李四: 好的"])), Some("张三2"));
    // A preview with a digit doesn't displace the name.
    assert_eq!(item_name(&texts(&["张三丰", "改到3点"])), Some("张三丰"));
    // Times, days and counts before a name nested deeper.
    assert_eq!(
        item_name(&texts(&["10:30 AM", "3", "Alice", "see you at 5"])),
        Some("Alice")
    );
    assert_eq!(
        item_name(&texts(&[
            "下午3:05",
            "昨天",
            "星期三",
            "周五",
            " 张三丰 ",
            "你好"
        ])),
        Some("张三丰")
    );
    assert_eq!(
        item_name(&texts(&["2m", "Yesterday", "Mon", "Bob"])),
        Some("Bob")
    );
    assert_eq!(item_name(&texts(&["12:01", "3"])), None);
    assert_eq!(item_name(&[]), None);
}

#[test]
fn times_dates_and_counts_never_name_a_row() {
    for time in [
        "10:30",
        "10:30 AM",
        "下午3:05",
        "2m",
        "3h",
        "5 min",
        "3分钟前",
        "2小时前",
        "2024/11/08",
        "2024-11-08",
        "11月8日",
        "8号",
        "昨天 10:30",
        "周五 9:00",
        "Mon",
        "星期三",
        "凌晨1:20",
        "2 mins",
        "1 hr",
        "2 hrs",
        "5 mins ago",
        "30s",
        "30 secs",
        "30秒前",
    ] {
        assert!(!names_row(time), "{time}");
    }
    for name in [
        "项目组2024",
        "张三2",
        "Room 101",
        "周天明",
        "周杰",
        "改到3点",
        "Alice",
    ] {
        assert!(names_row(name), "{name}");
    }
}

#[test]
fn only_explicit_single_right_clicks_can_request_a_context_menu() {
    for count in 1..=3 {
        for button in [Button::Left, Button::Middle, Button::Right] {
            let click = Click::new(button, count).unwrap();
            assert!(!click.supported_on_agent_display(true));
            assert_eq!(
                click.supported_on_agent_display(false),
                button == Button::Left || (button == Button::Right && count == 1)
            );
        }
    }
}

#[test]
fn the_wait_is_reported_in_tenths_of_a_second() {
    assert_eq!(waited_seconds(1_000, 13_470), 12.4);
    assert_eq!(waited_seconds(5_000, 4_000), 0.0);
}
