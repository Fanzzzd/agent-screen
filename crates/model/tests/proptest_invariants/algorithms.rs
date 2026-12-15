use crate::epoch;
use agent_screen_model::arrangement::{Role, Screen, Side, connected, parked_safely, plan};
use agent_screen_model::budget::{BUDGET_MS, ColorState, MadeLimit};
use agent_screen_model::keychord::{KeyChord, Modifiers, ParseError};
use agent_screen_model::model::Rect;
use agent_screen_model::phone_tree;
use agent_screen_model::tree::{changes, cut_depth};
use agent_screen_model::typing::{landed, landed_in, typed_text};
use agent_screen_model::web_preview::{PreviewToken, TOKEN_BYTES, TOKEN_HEX_LEN};
use pretty_assertions::assert_eq as pretty_assert_eq;
use proptest::prelude::*;
use std::time::Duration;

fn apply_plan(screens: &[Screen], moves: &[(u32, (f64, f64))]) -> Vec<Screen> {
    screens
        .iter()
        .map(|s| {
            let mut next = *s;
            if let Some(&(_, (x, y))) = moves.iter().find(|&&(id, _)| id == s.id) {
                next.rect = Rect::new(x, y, s.rect.width, s.rect.height);
            }
            next
        })
        .collect()
}

fn rects_overlap(a: Rect, b: Rect) -> bool {
    a.x < b.x + b.width && a.x + a.width > b.x && a.y < b.y + b.height && a.y + a.height > b.y
}

#[test]
fn preview_token_example_uses_pretty_assertions() {
    let bytes = [
        0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0xfe, 0xdc, 0xba, 0x98, 0x76, 0x54, 0x32,
        0x10,
    ];
    let token = PreviewToken::from_bytes(bytes);
    pretty_assert_eq!(token.to_hex(), "0123456789abcdeffedcba9876543210");
    pretty_assert_eq!(PreviewToken::parse(&token.to_hex()), Some(token));
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 128,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn arrangement_plan_never_overlaps_and_keeps_all_agent_displays_safely_parked(
        user_w in 1024_u16..=3840,
        user_h in 720_u16..=2160,
        second_user in prop::option::of((1024_u16..=2560, 720_u16..=1600, -400_i16..=400)),
        agent_sizes in prop::collection::vec((640_u16..=2560, 480_u16..=1600), 1..=8),
        side_left in any::<bool>(),
    ) {
        let side = if side_left { Side::Left } else { Side::Right };
        let mut screens = vec![Screen {
            id: 1,
            rect: Rect::new(0.0, 0.0, f64::from(user_w), f64::from(user_h)),
            role: Role::User,
        }];
        if let Some((w2, h2, y_off)) = second_user {
            screens.push(Screen {
                id: 2,
                rect: Rect::new(
                    f64::from(user_w),
                    f64::from(y_off),
                    f64::from(w2),
                    f64::from(h2),
                ),
                role: Role::User,
            });
        }
        for (idx, (w, h)) in agent_sizes.into_iter().enumerate() {
            let order = u64::try_from(idx + 1).unwrap();
            let id = u32::try_from(100 + idx).unwrap();
            // Start unparked overlapping the user's main screen.
            screens.push(Screen {
                id,
                rect: Rect::new(0.0, 0.0, f64::from(w), f64::from(h)),
                role: Role::Ours { order },
            });
        }

        let moves = plan(&screens, side);
        let placed = apply_plan(&screens, &moves);

        prop_assert!(connected(&placed), "planned arrangement disconnected");

        let users: Vec<Screen> = placed.iter().copied().filter(|s| s.role == Role::User).collect();
        let ours: Vec<Screen> = placed
            .iter()
            .copied()
            .filter(|s| matches!(s.role, Role::Ours { .. }))
            .collect();

        for (i, a) in ours.iter().enumerate() {
            prop_assert!(parked_safely(a.id, &placed, side), "display {} not parked safely", a.id);
            for u in &users {
                prop_assert!(!rects_overlap(a.rect, u.rect), "agent overlaps user");
            }
            for b in &ours[i + 1..] {
                prop_assert!(!rects_overlap(a.rect, b.rect), "agents overlap each other");
            }
        }
    }

    #[test]
    fn arrangement_plan_stays_connected_with_fixed_overhangs_and_pinned_displays(
        user_w in 1280_u16..=3200,
        user_h in 720_u16..=1800,
        fixed_rows in prop::collection::vec((640_u16..=1600, 480_u16..=1000), 1..=3),
        agent_sizes in prop::collection::vec((640_u16..=1920, 480_u16..=1400), 1..=6),
        pin_first in any::<bool>(),
        side_left in any::<bool>(),
    ) {
        let side = if side_left { Side::Left } else { Side::Right };
        let uw = f64::from(user_w);
        let uh = f64::from(user_h);
        let mut screens = vec![Screen {
            id: 1,
            rect: Rect::new(0.0, 0.0, uw, uh),
            role: Role::User,
        }];
        // Stack connected Fixed displays at the corner, including wider upper
        // rows that overhang narrower lower rows.
        let mut fixed_bottom = 0.0;
        for (idx, (fw, fh)) in fixed_rows.into_iter().enumerate() {
            let w = f64::from(fw);
            let h = f64::from(fh);
            let y = fixed_bottom - h;
            let x = if side_left { -w } else { uw };
            screens.push(Screen {
                id: u32::try_from(50 + idx).unwrap(),
                rect: Rect::new(x, y, w, h),
                role: Role::Fixed,
            });
            fixed_bottom = y;
        }
        // Optionally park the first agent display before adding the rest so
        // `plan` exercises both pinned and unparked displays together.
        for (idx, (w, h)) in agent_sizes.into_iter().enumerate() {
            let order = u64::try_from(idx + 1).unwrap();
            let id = u32::try_from(100 + idx).unwrap();
            screens.push(Screen {
                id,
                rect: Rect::new(0.0, 0.0, f64::from(w), f64::from(h)),
                role: Role::Ours { order },
            });
            if pin_first && idx == 0 {
                let first_plan = plan(&screens, side);
                screens = apply_plan(&screens, &first_plan);
            }
        }

        let moves = plan(&screens, side);
        let placed = apply_plan(&screens, &moves);

        prop_assert!(connected(&placed), "planned arrangement disconnected");
        let fixed_and_users: Vec<Screen> = placed
            .iter()
            .copied()
            .filter(|s| !matches!(s.role, Role::Ours { .. }))
            .collect();
        let ours: Vec<Screen> = placed
            .iter()
            .copied()
            .filter(|s| matches!(s.role, Role::Ours { .. }))
            .collect();
        for (i, a) in ours.iter().enumerate() {
            prop_assert!(parked_safely(a.id, &placed, side), "display {} not parked safely", a.id);
            for other in &fixed_and_users {
                prop_assert!(!rects_overlap(a.rect, other.rect), "agent overlaps user/fixed");
            }
            for b in &ours[i + 1..] {
                prop_assert!(!rects_overlap(a.rect, b.rect), "agents overlap each other");
            }
        }
    }

    #[test]
    fn keychord_parse_never_panics_and_preserves_modifiers(
        raw in "\\PC{0,64}",
        cmd in any::<bool>(),
        ctrl in any::<bool>(),
        alt in any::<bool>(),
        shift in any::<bool>(),
        key in prop::sample::select(vec!["a", "z", "0", "9", "Return", "Escape", "Tab", "space", "Left"]),
    ) {
        drop(KeyChord::parse(&raw));
        let ws_only: String = raw
            .chars()
            .filter(|c| c.is_whitespace() || *c == '+')
            .collect();
        prop_assert_eq!(KeyChord::parse(&ws_only), Err(ParseError::Empty));

        let mut parts = Vec::new();
        if cmd {
            parts.push("cmd");
        }
        if ctrl {
            parts.push("ctrl");
        }
        if alt {
            parts.push("alt");
        }
        if shift {
            parts.push("shift");
        }
        parts.push(key);
        let chord_str = parts.join("+");
        let parsed = KeyChord::parse(&chord_str).unwrap();
        prop_assert_eq!(
            parsed.modifiers,
            Modifiers {
                control: ctrl,
                shift,
                alt,
                command: cmd,
                function: false,
            }
        );
        // Modifiers are case-insensitive.
        let upper_mods: Vec<String> = parts[..parts.len() - 1]
            .iter()
            .map(|p| p.to_ascii_uppercase())
            .chain(std::iter::once(key.to_string()))
            .collect();
        prop_assert_eq!(KeyChord::parse(&upper_mods.join("+")), Ok(parsed));
    }

    #[test]
    fn typing_invariants_hold_for_line_endings_and_subsequences(
        prefix in "[a-z0-9 ]{0,16}",
        typed in "[a-z0-9]{1,16}",
        suffix in "[a-z0-9 ]{0,16}",
        lines in prop::collection::vec("[a-z0-9 ]{0,16}", 0..=8),
    ) {
        let crlf = lines.join("\r\n");
        let lf = lines.join("\n");
        prop_assert_eq!(typed_text(&crlf), lf);
        prop_assert!(landed(&typed, &typed));
        let wrapped = format!("{prefix}{typed}{suffix}");
        let appended = format!("{prefix}{typed}");
        prop_assert!(landed(&typed, &wrapped));
        prop_assert!(landed_in(&typed, &prefix, &appended));
        prop_assert!(landed_in(&typed, &prefix, &wrapped));
        // No change at all never counts as non-empty text landing.
        prop_assert!(!landed_in(&typed, &prefix, &prefix));
    }

    #[test]
    fn budget_made_limit_and_color_state_are_monotonic(
        limit in 1_usize..=8,
        window_ms in 100_u64..=5_000,
        records in 0_usize..=80,
        online in 1_usize..=20,
    ) {
        let base = epoch();
        let window = Duration::from_millis(window_ms);
        let mut made = MadeLimit::new(limit, window);
        for step in 0..limit {
            let t = base + Duration::from_millis(u64::try_from(step).unwrap());
            prop_assert_eq!(made.allows(t, None), Ok(()));
            made.record(t);
        }
        let at_cap = base + Duration::from_millis(u64::try_from(limit).unwrap());
        let wait = made.allows(at_cap, None).unwrap_err();
        prop_assert!(wait <= window);
        let after_window = base + window + Duration::from_millis(1);
        prop_assert_eq!(made.allows(after_window, None), Ok(()));

        let slow = ColorState {
            records: Some(records),
            helper_ready: false,
        };
        let fast = ColorState {
            records: Some(records),
            helper_ready: true,
        };
        prop_assert!(fast.request_ms(online) <= slow.request_ms(online));
        prop_assert!(slow.request_ms(online) <= slow.request_ms(online + 1));
        for state in [slow, fast] {
            let max_n = state.most_online().unwrap();
            if max_n > 0 {
                prop_assert!(state.request_ms(max_n) <= BUDGET_MS);
            }
            if max_n < 64 {
                prop_assert!(state.request_ms(max_n + 1) > BUDGET_MS);
            }
        }
    }

    #[test]
    fn preview_token_round_trips_strict_lowercase_hex(
        bytes in prop::array::uniform16(any::<u8>()),
    ) {
        let token = PreviewToken::from_bytes(bytes);
        let hex = token.to_hex();
        prop_assert_eq!(hex.len(), TOKEN_HEX_LEN);
        prop_assert!(hex.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f')));
        prop_assert_eq!(PreviewToken::parse(&hex), Some(token));
        prop_assert_eq!(token.as_bytes().len(), TOKEN_BYTES);
        let upper = hex.to_ascii_uppercase();
        if upper != hex {
            prop_assert_eq!(PreviewToken::parse(&upper), None);
        }
    }

    #[test]
    fn tree_diff_is_reflexive_cut_depth_conserves_counts_and_phone_xml_never_panics(
        lines in prop::collection::vec((0_usize..=5, "[a-z]{1,10}"), 0..=40),
        depth in 0_usize..=6,
        xml in "\\PC{0,128}",
    ) {
        let total = lines.len();
        let max_indent = lines.iter().map(|(indent, _)| *indent).max().unwrap_or(0);
        let tree: String = lines
            .into_iter()
            .enumerate()
            .map(|(idx, (indent, label))| {
                let id = idx + 1;
                format!("{}[{id}] button \"{label}\"", "  ".repeat(indent))
            })
            .collect::<Vec<_>>()
            .join("\n");
        prop_assert_eq!(changes(&tree, &tree), None);
        let cut = cut_depth(&tree, depth);
        if depth >= max_indent {
            prop_assert_eq!(&cut, &tree);
        }
        let mut accounted = 0_usize;
        for line in cut.lines() {
            let trimmed = line.trim_start();
            let line_depth = (line.len() - trimmed.len()) / 2;
            if let Some(rest) = trimmed.strip_prefix("… ") {
                let hidden: usize = rest
                    .strip_suffix(" more inside")
                    .and_then(|n| n.parse().ok())
                    .unwrap();
                prop_assert_eq!(line_depth, depth + 1);
                accounted += hidden;
            } else {
                prop_assert!(line_depth <= depth);
                accounted += 1;
            }
        }
        prop_assert_eq!(accounted, total);
        drop(phone_tree::parse_android_xml(&xml));
        drop(phone_tree::parse_ios_xml(&xml, 3.0));
    }
}
