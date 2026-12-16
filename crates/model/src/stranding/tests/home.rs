use super::*;

#[test]
fn a_spare_at_the_closed_lids_origin_cannot_claim_a_user_window() {
    let bounds = rect(0.0, 0.0, 1512.0, 982.0);
    let frame = rect(100.0, 80.0, 800.0, 600.0);
    let built_in = screen(1, bounds, User);
    let home = home_display(frame, &[built_in], |_| None);
    let spare = screen(736, bounds, Agent);
    assert_eq!(unheld_home(home, frame, &[spare], |_| Some(7)), None);
    let restore = Placement::Restore {
        frame,
        display: home,
    };
    assert_eq!(return_to(restore, 736, &[spare]), Return::Stay);
}

#[test]
fn only_the_original_still_unheld_agent_display_can_reclaim_a_window() {
    let original = screen(20, rect(2000.0, 0.0, 1280.0, 800.0), Agent);
    let frame = rect(2100.0, 80.0, 800.0, 600.0);
    let home = home_display(frame, &[original], |_| Some(7));
    let back = |screens: &[Screen]| unheld_home(home, frame, screens, |_| Some(7));
    assert_eq!(back(&[original]), Some((20, frame)));
    let other = Screen { id: 21, ..original };
    assert_eq!(back(&[other]), None);
    assert_eq!(back(&[original, other]), None);
    assert_eq!(
        back(&[Screen {
            serial: 99,
            ..original
        }]),
        None
    );
    assert_eq!(
        back(&[Screen {
            role: User,
            ..original
        }]),
        None
    );
    assert_eq!(unheld_home(home, frame, &[original], |_| None), None);
    assert_eq!(unheld_home(home, frame, &[original], |_| Some(8)), None);
    let held = home_display(frame, &[original], |_| None);
    assert_eq!(unheld_home(held, frame, &[original], |_| Some(7)), None);
    // The old spot is occupied, but the original display moved with its lifetime intact.
    let moved = Screen {
        bounds: original.bounds.offset(1280.0, 0.0),
        ..original
    };
    assert_eq!(back(&[other, moved]), Some((20, frame.offset(1280.0, 0.0))));
}

#[test]
fn an_external_display_keeps_its_window_until_unplugged() {
    let external = screen(2, rect(1500.0, 0.0, 1920.0, 1080.0), User);
    let main = screen(1, rect(0.0, 0.0, 1500.0, 980.0), User);
    let frame = rect(1700.0, 80.0, 800.0, 600.0);
    let display = home_display(frame, &[main, external], |_| None);
    let restore = Placement::Restore { frame, display };
    let moved = Screen {
        bounds: external.bounds.offset(-3420.0, 0.0),
        ..external
    };
    let replacement = Screen {
        serial: 42,
        ..external
    };
    assert_eq!(
        return_to(
            restore,
            1,
            &[main, screen(3, external.bounds, Agent), moved]
        ),
        Return::Home {
            frame: frame.offset(-3420.0, 0.0),
            screen: moved
        }
    );
    assert_eq!(returns(restore, 1, &[main, replacement]), To::Placed(1));
    assert_eq!(returns(restore, 1, &[main]), To::Placed(1));
    assert_eq!(
        home_display(frame, &[external, replacement], |_| None),
        None
    );
}
