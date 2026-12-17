use super::*;

const MORNING: &str = include_str!("../../../testdata/issue-220-displays.log");
const LIVE_E2E: &str = include_str!("../../../testdata/issue-220-live-e2e.log");
const LIVE_INSTALLED: &str = include_str!("../../../testdata/issue-220-live-installed.log");

/// The `online=[…]` list of a `parking failed` line, as screens.
fn online(line: &str) -> Vec<Screen> {
    let list = line.split("online=[").nth(1).unwrap().trim_end_matches(']');
    list.split("; ")
        .map(|entry| {
            // `82 other instance 1728,-800 1280x800`: the role may
            // have a space, the frame is the last two words.
            let parts: Vec<&str> = entry.split(' ').collect();
            let role = match parts[1] {
                "user" => Role::User,
                "ours" => OURS,
                _ => Role::Fixed,
            };
            let n = parts.len();
            Screen {
                id: parts[0].parse().unwrap(),
                rect: rect(parts[n - 2], parts[n - 1]),
                role,
            }
        })
        .collect()
}

#[test]
fn every_failed_parking_in_the_logs_was_a_display_on_the_users_screen() {
    let failures: Vec<&str> = [MORNING, LIVE_E2E, LIVE_INSTALLED]
        .iter()
        .flat_map(|log| log.lines())
        .filter(|l| l.contains("parking failed"))
        .collect();
    assert_eq!(failures.len(), 9 + 2 + 36);
    for line in failures {
        let new: u32 = field(line, "display=").parse().unwrap();
        let landed = landing(new, &[built_in()], &online(line), &[]);
        assert_eq!(landed, Landing::OnUser { user: 1 }, "{line}");
    }
}

#[test]
fn a_new_display_at_the_main_displays_origin_lands_on_it() {
    // 09:58:42: display 66 came up at 0,0 while the built-in was still
    // at its own mode.
    let new = screen(66, OURS, 0., 0., 1280., 800.);
    let landed = landing(66, &[built_in()], &[built_in(), new], &[]);
    assert_eq!(landed, Landing::OnUser { user: 1 });
    assert!(landed.takes_user_display());
}

#[test]
fn a_new_display_in_a_mirror_set_lands_on_the_user_display_in_it() {
    let new = screen(9, OURS, 1728., -800., 1280., 800.);
    assert_eq!(
        landing(9, &[built_in()], &[built_in(), new], &[9, 1]),
        Landing::OnUser { user: 1 }
    );
}

#[test]
fn a_user_display_that_took_the_new_displays_size_was_resized() {
    // 09:58:43: display 67 came up beside the built-in, which already
    // ran at 1280x800 for the display it mirrored.
    let shrunk = screen(1, Role::User, 0., 0., 1280., 800.);
    let new = screen(67, OURS, 1280., 0., 1280., 800.);
    assert_eq!(
        landing(67, &[built_in()], &[shrunk, new], &[]),
        Landing::UserResized {
            user: 1,
            from: (1728., 1117.),
            to: (1280., 800.)
        }
    );
}

#[test]
fn a_user_resolution_change_meanwhile_is_not_the_new_displays_doing() {
    // The user picks 1512x982, or Sidecar reshapes the screens, while
    // the new display parks off the corner.
    let changed = screen(1, Role::User, 0., 0., 1512., 982.);
    let new = screen(9, OURS, 1512., -800., 1280., 800.);
    assert_eq!(
        landing(9, &[built_in()], &[changed, new], &[]),
        Landing::Clear
    );
    // The same change with the user display in a mirror set counts.
    assert!(landing(9, &[built_in()], &[changed, new], &[1]).takes_user_display());
}

#[test]
fn displays_beside_or_parked_off_the_users_screen_are_clear() {
    // 2026-11-17 15:33:38, and after the restart at 10:32:41.
    for (x, y) in [(-1280., 0.), (1728., -800.), (1728., -1600.), (1728., 0.)] {
        let new = screen(9, OURS, x, y, 1280., 800.);
        assert_eq!(
            landing(9, &[built_in()], &[built_in(), new], &[]),
            Landing::Clear
        );
    }
    assert_eq!(
        landing(9, &[built_in()], &[built_in()], &[]),
        Landing::Clear
    );
}

#[test]
fn another_agent_display_at_the_new_displays_place_is_not_the_users() {
    let closet = screen(6, Role::Fixed, 1728., 1117., 2560., 1440.);
    let new = screen(9, OURS, 1728., 1117., 1280., 800.);
    assert_eq!(
        landing(9, &[built_in(), closet], &[built_in(), closet, new], &[]),
        Landing::Clear
    );
}

#[test]
fn the_next_unit_is_five_plus_the_virtual_displays_online() {
    // 11:55:32: built-in 0, closet 5, Agent Displays 6, 7 and 8.
    assert_eq!(next_unit(&[0, 5, 6, 7, 8]), 9);
    // 09:58:16: closet 5 and Agent Displays 8, 9 and 11.
    assert_eq!(next_unit(&[0, 5, 8, 9, 11]), 9);
    // 10:32:41, after the restart: the closet alone.
    assert_eq!(next_unit(&[0, 5]), 6);
}

/// Replays the logs' `create_display` calls of 2026-11-18 under the new
/// rules: each instance has its own guard, and mirrors go through one
/// shared record, as the app's file. The units online are tracked from
/// the logs, and every logged display got the unit `next_unit` gives.
/// A call starts at a `created` line that doesn't follow another of its
/// instance (unit-twin retries do). Each mirror refuses for 30 minutes,
/// so 3 of the 47 calls the logs show on the user's screen still reach
/// it: at 09:58, 10:29 and 11:55.
#[test]
fn the_logged_day_puts_three_displays_on_the_users_screen_not_forty_seven() {
    let mut lines: Vec<(&str, &str)> = MORNING
        .lines()
        .filter(|l| l.starts_with("2026-11-18"))
        .map(|l| ("installed", l))
        .chain(LIVE_E2E.lines().map(|l| ("e2e", l)))
        .chain(LIVE_INSTALLED.lines().map(|l| ("installed", l)))
        .collect();
    lines.sort_by_key(|&(_, l)| &l[..23]);

    // Built-in 0, closet 5, and displays 38, 39 and 54 (units 8, 9, 11).
    let mut units: Vec<u32> = vec![0, 5, 8, 9, 11];
    let mut file = BadUnits::new();
    let mut guards = [CreationGuard::new(), CreationGuard::new()];
    let mut previous_created = [false, false];
    let (mut on_user, mut refused, mut parked) = (0, 0, 0);
    for (instance, line) in lines {
        let i = usize::from(instance == "e2e");
        if line.contains(" app started ") {
            guards[i] = CreationGuard::new();
            if instance == "installed" {
                // The app's displays ended with it.
                units = vec![0, 5];
            }
        }
        let is_created = line.contains(" created ");
        if is_created && !previous_created[i] {
            let unit: u32 = field(line, "unit=").parse().unwrap();
            if line[11..].starts_with("11:55") {
                // 82, 83 and 85 since 10:32 and 11:35 (units 6 to 8).
                units = vec![0, 5, 6, 7, 8];
            }
            let now = now(&units, secs_of(line));
            assert_eq!(now.next_unit, unit, "{line}");
            let made = created(line);
            if guards[i].refusal(&file, &now).is_some() {
                refused += 1;
            } else if landing(made.id, &[built_in()], &[built_in(), made], &[]).takes_user_display()
            {
                on_user += 1;
                let outcome = Outcome::Mirrored {
                    unit,
                    online: now.online,
                    at: now.wall,
                };
                guards[i].record(outcome, SESSION);
                file.add(SESSION, unit, now.online, now.wall);
            } else {
                parked += 1;
                guards[i].record(Outcome::Parked, SESSION);
                units.push(unit);
            }
        }
        previous_created[i] = is_created;
    }
    // 9 calls before the restart, 2 of the e2e instance and 36 of the
    // installed app from 11:56 to 12:19, all unit 9; 3 after the
    // restart, units 6 to 8.
    assert_eq!((on_user, refused, parked), (3, 44, 3));
}

/// The first display of a call is clear but shares a unit, and the
/// retry lands on the user's screen with unit 10, as display 65 did by
/// 09:58:26. Once both are gone the next unit is 9 again, which no
/// mirror had: the count of displays online still refuses.
#[test]
fn a_unit_twin_retry_that_lands_on_the_user_refuses_the_next_call() {
    let units = [0, 5, 8, 9, 11];
    let mut guard = CreationGuard::new();
    let twin = screen(64, OURS, -1280., 0., 1280., 800.);
    assert_eq!(
        landing(64, &[built_in()], &[built_in(), twin], &[]),
        Landing::Clear
    );
    let retry = screen(65, OURS, 0., 0., 1280., 800.);
    assert!(landing(65, &[built_in()], &[built_in(), twin, retry], &[]).takes_user_display());
    guard.record(
        Outcome::Mirrored {
            unit: 10,
            online: units.len(),
            at: 0,
        },
        SESSION,
    );
    let why = guard.refusal(&BadUnits::new(), &now(&units, 0)).unwrap();
    assert!(why.contains("Do not retry create_display"), "{why}");
    // A display more or less online: another unit, another count.
    assert_eq!(
        guard.refusal(&BadUnits::new(), &now(&[0, 5, 8, 11], 0)),
        None
    );
}

#[test]
fn another_instances_mirror_refuses_through_the_file() {
    let mut file = BadUnits::new();
    file.add(SESSION, 9, 5, 0);
    let guard = CreationGuard::new();
    assert!(guard.refusal(&file, &now(&[0, 5, 6, 7, 8], 0)).is_some());
    assert_eq!(guard.refusal(&file, &now(&[0, 5, 6, 7], 0)), None);
    // Another session's record refuses nothing.
    let other = Now {
        session: "another",
        ..now(&[0, 5, 6, 7, 8], 0)
    };
    assert_eq!(guard.refusal(&file, &other), None);
    let unknown = Now {
        session: "",
        ..now(&[0, 5, 6, 7, 8], 0)
    };
    assert_eq!(guard.refusal(&file, &unknown), None);
}

#[test]
fn a_mirror_in_a_new_session_replaces_the_old_record() {
    let mut bad = BadUnits::new();
    bad.add("A", 9, 5, 0);
    bad.add("B", 10, 6, 1);
    assert_eq!(bad.units.keys().collect::<Vec<_>>(), [&10]);
    assert_eq!(bad.counts.keys().collect::<Vec<_>>(), [&6]);
}

#[test]
fn bad_units_survive_the_file_and_nothing_else_parses() {
    let mut bad = BadUnits::new();
    bad.add(SESSION, 9, 5, 1_794_800_000);
    let back = BadUnits::from_json(&bad.to_json()).unwrap();
    assert_eq!(back, bad);
    assert_eq!(
        BadUnits::from_json(&serde_json::json!({ "units": [[9, 1]], "counts": [[5, 1]] })),
        None
    );
    // The first version's lists without times.
    assert_eq!(
        BadUnits::from_json(&serde_json::json!({ "session": "A", "units": [9], "counts": [5] })),
        None
    );
    assert_eq!(
        BadUnits::from_json(
            &serde_json::json!({ "session": "A", "units": [["9", 1]], "counts": [] })
        ),
        None
    );
}

#[test]
fn a_mirror_refuses_for_thirty_minutes_and_says_how_long() {
    let units = [0, 5, 6, 7, 8];
    let mut file = BadUnits::new();
    file.add(SESSION, 9, 5, 1000);
    let guard = CreationGuard::new();
    let why = guard.refusal(&file, &now(&units, 1000)).unwrap();
    assert!(why.contains("in 30 min"), "{why}");
    assert!(why.contains("Allow New Displays"), "{why}");
    assert!(
        guard
            .refusal(&file, &now(&units, 1000 + BAD_UNIT_SECS - 1))
            .is_some()
    );
    assert_eq!(
        guard.refusal(&file, &now(&units, 1000 + BAD_UNIT_SECS)),
        None
    );
    // A clock set back keeps the record until it passes again.
    assert!(guard.refusal(&file, &now(&units, 10)).is_some());
}

#[test]
fn allowing_new_displays_clears_this_processs_record() {
    let units = [0, 5, 6, 7, 8];
    let mut guard = CreationGuard::new();
    guard.record(
        Outcome::Mirrored {
            unit: 9,
            online: 5,
            at: 0,
        },
        SESSION,
    );
    let none = BadUnits::new();
    assert!(guard.paused_by_mirror(&none, &now(&units, 1)));
    guard.clear_bad_units();
    assert!(!guard.paused_by_mirror(&none, &now(&units, 1)));
    assert_eq!(guard.refusal(&none, &now(&units, 1)), None);
}

#[test]
fn the_later_of_two_records_counts() {
    let mut mine = BadUnits::new();
    mine.add(SESSION, 9, 5, 0);
    let mut file = BadUnits::new();
    file.add(SESSION, 9, 5, 1000);
    let merged = mine.merged(&file, SESSION);
    assert_eq!(
        merged.refuses_for(&now(&[0, 5, 6, 7, 8], 1000)),
        Some(BAD_UNIT_SECS)
    );
}

#[test]
fn two_failures_with_the_same_displays_pause_creation_for_ten_minutes() {
    let units = [0, 5, 6];
    let mut guard = CreationGuard::new();
    let failed = |secs| Outcome::Failed {
        online: units.len(),
        secs,
    };
    let none = BadUnits::new();
    guard.record(failed(100), SESSION);
    assert_eq!(guard.refusal(&none, &now(&units, 101)), None);
    guard.record(failed(110), SESSION);
    let why = guard.refusal(&none, &now(&units, 111)).unwrap();
    assert!(why.contains("Do not retry create_display now"), "{why}");
    assert!(why.contains("in 10 min"), "{why}");
    // Ten minutes on, or with a display more online, it may try again.
    assert_eq!(guard.refusal(&none, &now(&units, 710)), None);
    assert_eq!(guard.refusal(&none, &now(&[0, 5, 6, 7], 111)), None);
}

#[test]
fn failures_with_other_displays_online_or_a_reused_spare_start_over() {
    let mut guard = CreationGuard::new();
    let none = BadUnits::new();
    guard.record(Outcome::Failed { online: 3, secs: 0 }, SESSION);
    guard.record(Outcome::Failed { online: 4, secs: 1 }, SESSION);
    assert_eq!(guard.refusal(&none, &now(&[0, 5, 6, 7], 2)), None);
    guard.record(Outcome::Failed { online: 4, secs: 2 }, SESSION);
    assert!(guard.refusal(&none, &now(&[0, 5, 6, 7], 3)).is_some());
    guard.record(Outcome::Reused, SESSION);
    assert_eq!(guard.refusal(&none, &now(&[0, 5, 6, 7], 4)), None);
}

/// Overnight, with the user's displays asleep, every spare failed to
/// park, and two failures refused agents' displays for 10 minutes.
#[test]
fn failures_while_the_users_displays_sleep_refuse_nothing() {
    let units = [0, 5, 6];
    let mut guard = CreationGuard::new();
    let none = BadUnits::new();
    for _ in 0..5 {
        guard.record(Outcome::Unverifiable, SESSION);
    }
    assert_eq!(guard.refusal(&none, &now(&units, 10)), None);
    // One real failure before the sleep still counts with one after.
    guard.record(
        Outcome::Failed {
            online: 3,
            secs: 20,
        },
        SESSION,
    );
    guard.record(Outcome::Unverifiable, SESSION);
    assert_eq!(guard.refusal(&none, &now(&units, 21)), None);
    guard.record(
        Outcome::Failed {
            online: 3,
            secs: 22,
        },
        SESSION,
    );
    assert!(guard.refusal(&none, &now(&units, 23)).is_some());
}
