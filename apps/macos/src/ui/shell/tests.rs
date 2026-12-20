#[cfg(test)]
mod tests {
    use super::*;

    fn same(a: NSRect, b: NSRect) -> bool {
        (a.origin.x, a.origin.y, a.size.width, a.size.height)
            == (b.origin.x, b.origin.y, b.size.width, b.size.height)
    }

    #[test]
    fn a_card_inside_the_screen_stays_put() {
        let screen = rect(0.0, 0.0, 1440.0, 875.0);
        let card = rect(100.0, 100.0, 800.0, 500.0);
        assert!(same(keep_inside(card, screen), card));
    }

    #[test]
    fn a_card_past_an_edge_moves_back_in() {
        let screen = rect(0.0, 0.0, 1440.0, 875.0);
        let card = rect(1000.0, 600.0, 800.0, 500.0);
        assert!(same(
            keep_inside(card, screen),
            rect(640.0, 375.0, 800.0, 500.0)
        ));
    }

    #[test]
    fn the_give_menu_stays_on_the_screen_it_opens_on() {
        let left = (rect(0.0, 0.0, 1440.0, 900.0), rect(0.0, 0.0, 1440.0, 875.0));
        let right = (
            rect(1440.0, 0.0, 1920.0, 1080.0),
            rect(1440.0, 0.0, 1920.0, 1055.0),
        );
        let screens = [left, right];
        // Room below and to the right: it hangs from the point.
        assert!(same(
            picker_frame((100.0, 800.0), 300.0, &screens),
            rect(100.0, 500.0, 380.0, 300.0)
        ));
        // Near the left screen's right edge: it moves left, not onto the
        // other screen.
        assert!(same(
            picker_frame((1300.0, 800.0), 300.0, &screens),
            rect(1060.0, 500.0, 380.0, 300.0)
        ));
        // Near the bottom: it moves up.
        assert!(same(
            picker_frame((3200.0, 200.0), 300.0, &screens),
            rect(2980.0, 0.0, 380.0, 300.0)
        ));
        // A point just off every screen: the nearest one.
        assert!(same(
            picker_frame((-10.0, 800.0), 300.0, &screens),
            rect(0.0, 500.0, 380.0, 300.0)
        ));
        assert!(same(
            picker_frame((50.0, 800.0), 300.0, &[]),
            rect(50.0, 500.0, 380.0, 300.0)
        ));
    }

    #[test]
    fn a_card_taller_than_the_screen_keeps_its_header_in_view() {
        let screen = rect(0.0, 0.0, 1440.0, 875.0);
        let card = rect(100.0, -300.0, 800.0, 1000.0);
        assert!(same(
            keep_inside(card, screen),
            rect(100.0, -125.0, 800.0, 1000.0)
        ));
    }
}

#[cfg(test)]
mod peek_input_tests {
    use super::peek::{peek_activation, peek_outside_press, peek_timer_effect};
    use crate::mac::native::status_icon_event;
    use agent_screen_model::peek::{Effect, Intent, Mode, OPEN_DELAY_MS, Pointer, Timing};
    use objc2_app_kit::NSEventType;

    const ICON: Pointer = Pointer {
        icon: true,
        peek: false,
    };
    const OUT: Pointer = Pointer {
        icon: false,
        peek: false,
    };
    fn hover() -> Intent {
        let mut intent = Intent::default();
        intent.pointer(ICON, 0, Timing::default());
        let timer = intent.pending().unwrap();
        assert_eq!(
            peek_timer_effect(&mut intent, timer, ICON, OPEN_DELAY_MS, true),
            Effect::Show
        );
        intent
    }

    #[test]
    fn peek_shell_right_down_without_valid_up_does_not_freeze_hover() {
        let mut intent = hover();
        // A right press dragged out may never yield the button's valid-up
        // action. It must not arm the left-click transaction at all.
        if let Some(down) = status_icon_event(Some(NSEventType::RightMouseDown), 9) {
            peek_activation(&mut intent, &down, ICON, 301);
        }
        intent.pointer(OUT, 302, Timing::default());
        let close = intent
            .pending()
            .expect("right down must not freeze hover departure");
        assert_eq!(
            peek_timer_effect(&mut intent, close, OUT, close.due_ms, true),
            Effect::Hide
        );
        assert_eq!(intent.mode(), Mode::Closed);
        assert!(matches!(
            status_icon_event(Some(NSEventType::RightMouseUp), 10),
            Some(crate::mac::native::Native::IconClicked {
                right: true,
                mouse: true
            })
        ));
    }

    #[test]
    fn peek_shell_native_hover_click_pins_without_a_hide_effect() {
        let mut intent = hover();
        let down = status_icon_event(Some(NSEventType::LeftMouseDown), 1).unwrap();
        let up = status_icon_event(Some(NSEventType::LeftMouseUp), 2).unwrap();
        assert_eq!(peek_activation(&mut intent, &down, ICON, 301), Effect::None);
        assert_eq!(
            peek_outside_press(&mut intent, ICON, ICON, 301),
            Effect::None
        );
        assert_eq!(peek_activation(&mut intent, &up, ICON, 302), Effect::Show);
        assert_eq!(intent.mode(), Mode::Pinned);
        assert_eq!(peek_activation(&mut intent, &up, ICON, 303), Effect::None);
        let next_down = status_icon_event(Some(NSEventType::LeftMouseDown), 3).unwrap();
        peek_activation(&mut intent, &next_down, ICON, 1000);
        assert_eq!(peek_activation(&mut intent, &up, ICON, 1001), Effect::Hide);
        assert_eq!(intent.mode(), Mode::Closed);
    }

    #[test]
    fn peek_shell_press_crosses_hover_deadline_without_timer_activation() {
        let mut intent = Intent::default();
        intent.pointer(ICON, 0, Timing::default());
        let timer = intent.pending().unwrap();
        let down = status_icon_event(Some(NSEventType::LeftMouseDown), 1).unwrap();
        let up = status_icon_event(Some(NSEventType::LeftMouseUp), 2).unwrap();
        assert_eq!(
            peek_activation(&mut intent, &down, ICON, OPEN_DELAY_MS - 1),
            Effect::None
        );
        assert_eq!(
            peek_timer_effect(&mut intent, timer, ICON, OPEN_DELAY_MS + 1, true),
            Effect::None
        );
        assert_eq!(intent.mode(), Mode::Closed);
        assert_eq!(
            peek_activation(&mut intent, &up, ICON, OPEN_DELAY_MS + 20),
            Effect::Show
        );
        assert_eq!(intent.mode(), Mode::Pinned);
    }

    #[test]
    fn peek_shell_dismiss_between_down_and_up_cannot_reopen() {
        let mut intent = hover();
        let keyboard = status_icon_event(None, 0).unwrap();
        peek_activation(&mut intent, &keyboard, ICON, 301);
        let down = status_icon_event(Some(NSEventType::LeftMouseDown), 1).unwrap();
        let up = status_icon_event(Some(NSEventType::LeftMouseUp), 2).unwrap();
        peek_activation(&mut intent, &down, ICON, 400);
        assert_eq!(peek_outside_press(&mut intent, OUT, OUT, 401), Effect::Hide);
        assert_eq!(peek_activation(&mut intent, &up, ICON, 402), Effect::None);
        assert_eq!(intent.mode(), Mode::Closed);
    }

    #[test]
    fn peek_shell_timer_rechecks_permission_and_stale_close_after_pin() {
        let mut intent = Intent::default();
        intent.pointer(ICON, 0, Timing::default());
        let open = intent.pending().unwrap();
        assert_eq!(
            peek_timer_effect(&mut intent, open, ICON, 300, false),
            Effect::None
        );
        assert_eq!(
            peek_timer_effect(&mut intent, open, ICON, 301, true),
            Effect::None
        );
        let mut intent = hover();
        intent.pointer(OUT, 400, Timing::default());
        let close = intent.pending().unwrap();
        let activate = status_icon_event(None, 0).unwrap();
        assert_eq!(
            peek_activation(&mut intent, &activate, ICON, 450),
            Effect::Show
        );
        assert_eq!(
            peek_timer_effect(&mut intent, close, OUT, 1000, true),
            Effect::None
        );
        assert_eq!(intent.mode(), Mode::Pinned);
    }
}

#[cfg(test)]
mod onboarding_tests {
    use super::setup_clients::{agents_home_for, live_clients};

    #[test]
    fn live_comes_only_from_this_runs_sessions() {
        assert!(live_clients(&[]).is_empty());
        assert_eq!(
            live_clients(&["Claude Code".into(), "Agent".into(), "cursor-vscode".into()]),
            vec!["claude-code", "cursor"]
        );
    }

    #[test]
    fn client_hooks_write_only_under_a_test_home() {
        let home = || Some(std::ffi::OsString::from("/tmp/agents-home"));
        assert_eq!(
            agents_home_for(true, home()),
            Some(std::path::PathBuf::from("/tmp/agents-home"))
        );
        // No hooks, no variable, empty or relative: the user's home, and
        // the hooks refuse.
        assert_eq!(agents_home_for(false, home()), None);
        assert_eq!(agents_home_for(true, None), None);
        assert_eq!(agents_home_for(true, Some("".into())), None);
        assert_eq!(agents_home_for(true, Some("rel/home".into())), None);
    }
}

#[cfg(test)]
mod dock_slot_tests {
    use super::DockSlot;

    #[test]
    fn finish_accepts_only_active_generation_and_cancel_invalidates_it() {
        let mut slot = DockSlot::default();
        assert!(!slot.is_opening());

        let (g1, _tx1) = slot.begin();
        assert!(slot.is_opening());
        assert!(slot.pending().is_some());
        assert!(!slot.finish(g1.wrapping_add(1)));
        assert!(slot.is_opening());
        assert!(slot.finish(g1));
        assert!(!slot.is_opening());
        assert!(!slot.finish(g1));

        // Cancel invalidates an in-flight open and keeps a subsequent open isolated.
        let (g2, _tx2) = slot.begin();
        slot.cancel();
        assert!(!slot.is_opening());
        assert!(!slot.finish(g2));

        let (g3, _tx3) = slot.begin();
        assert_ne!(g2, g3);
        assert!(!slot.finish(g2));
        assert!(slot.is_opening());
        assert!(slot.finish(g3));
        assert!(!slot.is_opening());
    }
}
