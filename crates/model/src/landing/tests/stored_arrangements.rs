use super::*;

#[derive(Clone, Copy)]
enum CheckFailure {
    Failed,
    Volatile,
}

#[test]
fn landing_releases_when_the_arrangement_check_fails() {
    assert_eq!(
        OnLanding::after_checks(Err(CheckFailure::Failed), Ok(OnLanding::Unmirror)),
        OnLanding::Release
    );
}

#[test]
fn landing_releases_when_the_history_write_fails() {
    assert_eq!(
        OnLanding::after_checks(Ok(OnLanding::Unmirror), Err(CheckFailure::Failed)),
        OnLanding::Release
    );
}

#[test]
fn landing_releases_when_either_write_is_volatile() {
    let volatile = Err(CheckFailure::Volatile);
    let allowed = Ok(OnLanding::Unmirror);
    assert_eq!(
        OnLanding::after_checks(volatile, allowed),
        OnLanding::Release
    );
    assert_eq!(
        OnLanding::after_checks(allowed, volatile),
        OnLanding::Release
    );
}

#[test]
fn landing_unmirrors_when_both_checks_allow_it() {
    let allowed = Ok::<_, CheckFailure>(OnLanding::Unmirror);
    assert_eq!(
        OnLanding::after_checks(allowed, allowed),
        OnLanding::Unmirror
    );
}

const STORED_LOG: &str = include_str!("../../../testdata/issue-220-stored.log");
const STORED_ARRANGEMENTS: &str =
    include_str!("../../../testdata/issue-220-stored-arrangements.txt");

/// The names the fixture gives the displays of these serials in place
/// of their UUIDs.
fn uuid_of_serial(serial: u32) -> String {
    match serial {
        1..=3 | 10_001..=10_016 => format!("serial{serial}"),
        _ => panic!("serial {serial}"),
    }
}

fn fixed_displays() -> Vec<(String, (u32, u32))> {
    vec![
        ("builtin".to_string(), (1728, 1117)),
        ("closet".to_string(), (2560, 1440)),
    ]
}

fn size_of(line: &str) -> (u32, u32) {
    let (w, h) = field(line, "size=").split_once('x').unwrap();
    (w.parse().unwrap(), h.parse().unwrap())
}

/// `WindowServer`'s stored arrangements as its plist holds them: one per
/// set of displays, the last stored.
type WindowServerStore = std::collections::BTreeMap<String, String>;

fn store_of(keys: &[&str]) -> WindowServerStore {
    keys.iter()
        .map(|k| (display_set(k), k.to_string()))
        .collect()
}

/// `WindowServer` as the logs of 2026-11-17 and 2026-11-18 show it: a set
/// whose stored arrangement fits gets it, and any other set gets the
/// default, which since 17:05 mirrors the built-in display.
fn windowserver_mirrors(store: &WindowServerStore, key: &str) -> bool {
    store.get(&display_set(key)).map(String::as_str) != Some(key)
}

#[test]
fn the_arrangement_key_is_every_display_and_its_size_in_any_order() {
    let a = arrangement_key(&[
        ("closet".into(), (2560, 1440)),
        ("builtin".into(), (1728, 1117)),
        ("serial1".into(), (1280, 800)),
    ]);
    let b = arrangement_key(&[
        ("serial1".into(), (1280, 800)),
        ("builtin".into(), (1728, 1117)),
        ("closet".into(), (2560, 1440)),
    ]);
    assert_eq!(a, b);
    assert_eq!(a, "builtin@1728x1117 closet@2560x1440 serial1@1280x800");
    // The same displays at another size are another arrangement of the
    // same set, which WindowServer keeps one of.
    let resized = arrangement_key(&[
        ("builtin".into(), (1728, 1117)),
        ("serial1".into(), (1280, 1200)),
        ("closet".into(), (2560, 1440)),
    ]);
    assert_ne!(a, resized);
    assert_eq!(display_set(&a), display_set(&resized));
    assert_eq!(display_set(&a), "builtin closet serial1");
}

/// The creations of the logs against `WindowServer`'s stored
/// arrangements, under the new rule.
struct Replay {
    /// `WindowServer`'s stored arrangements.
    store: WindowServerStore,
    /// Agent Screen's displays online: id, UUID and size.
    ours: Vec<(u32, String, (u32, u32))>,
    stored: StoredSets,
    flashes: Vec<String>,
    parked_from_store: usize,
    /// Arrangements whose landing was released, and creations the
    /// refusal after it stopped.
    releases: Vec<String>,
    refused: usize,
    refused_until: u64,
    mirrors: RecentMirrors,
}

impl Replay {
    fn new(store: WindowServerStore) -> Self {
        Self {
            store,
            ours: Vec::new(),
            stored: StoredSets::new(),
            flashes: Vec::new(),
            parked_from_store: 0,
            releases: Vec::new(),
            refused: 0,
            refused_until: 0,
            mirrors: RecentMirrors::new(),
        }
    }

    /// A `created` or `released` line; whether macOS mirrored it.
    fn line(&mut self, line: &str) -> bool {
        let id: u32 = field(line, "display=").parse().unwrap();
        if line.contains(" released ") {
            self.ours.retain(|(d, _, _)| *d != id);
            return false;
        }
        let at = wall_of(line);
        if at < self.refused_until {
            self.refused += 1;
            return false;
        }
        let serial: u32 = field(line, "serial=").parse().unwrap();
        let new = (uuid_of_serial(serial), size_of(line));
        let mut set = fixed_displays();
        set.extend(self.ours.iter().map(|(_, u, s)| (u.clone(), *s)));
        set.push(new.clone());
        let key = arrangement_key(&set);
        let mirrors = windowserver_mirrors(&self.store, &key);
        if mirrors {
            self.flashes.push(key.clone());
            let set = self.stored.on_landing(&key, at);
            let decision = OnLanding::after_checks::<()>(Ok(set), Ok(self.mirrors.on_landing(at)));
            self.mirrors.landed(at);
            if decision == OnLanding::Release {
                self.releases.push(key.clone());
                if set == OnLanding::Release {
                    self.stored.forget(&key);
                }
                self.refused_until = at + BAD_UNIT_SECS;
                return true;
            }
            // Unmirrored, parked and stored permanently.
            self.store.insert(display_set(&key), key.clone());
            self.stored.stored(&key, at);
        } else {
            self.parked_from_store += 1;
        }
        self.ours.push((id, new.0, new.1));
        mirrors
    }
}

/// Replays the creations of 2026-11-18 from 10:32 on against the
/// arrangements `WindowServer` had stored: each landed parked exactly when
/// its set had one (13:38, serial 3, at 1728,-2400), and the one that
/// didn't (13:56, serial 10001; its set was stored at 1728x1117) landed
/// on the built-in display. Under the new rule that one is unmirrored and
/// its arrangement stored, so the same call lands parked next time: one
/// flash for the set and size, never repeated.
#[test]
fn a_set_flashes_once_then_lands_parked_from_its_stored_arrangement() {
    let mut replay = Replay::new(store_of(
        &STORED_ARRANGEMENTS
            .lines()
            .filter(|l| !l.starts_with('#') && !l.is_empty())
            .collect::<Vec<_>>(),
    ));
    for line in STORED_LOG.lines() {
        if line.contains("on the user's screen") {
            // Under the new rule display 261 stays.
            continue;
        }
        let mirrors = replay.line(line);
        if line.contains(" created ") {
            let made = created(line);
            let logged = landing(made.id, &[built_in()], &[built_in(), made], &[]);
            assert_eq!(mirrors, logged.takes_user_display(), "{line}");
        }
    }
    // 10:32, 10:42, 11:35 and 13:38 from stored arrangements; 13:56 once.
    assert_eq!(replay.parked_from_store, 4);
    assert_eq!(replay.flashes.len(), 1);
    assert!(replay.flashes[0].contains("serial10001@1280x800"));

    // The same call again, once display 261 has gone: no flash.
    replay.line(
        "2026-11-18 14:30:00.000 released display=261 unit=6 at=1728,-800 size=1280x800 done",
    );
    let again = "2026-11-18 14:30:10.000 created display=262 unit=6 at=1728,-800 size=1280x800 serial=10001";
    assert!(!replay.line(again));
    assert_eq!(replay.flashes.len(), 1);
    assert_eq!(replay.parked_from_store, 5);
}

/// Seconds since 1970 of a log line's time, read as UTC: only the
/// differences count.
fn wall_of(line: &str) -> u64 {
    let day: u64 = line[8..10].parse().unwrap();
    day * 86_400 + secs_of(line)
}

/// The e2e instance's creations of 2026-11-18 from 14:34 to 16:44, with
/// the installed app's displays offline: one set of displays (built-in,
/// closet, serial 10001) at 1280x800, 1200x800, 1152x800, then 1280x800
/// again. `WindowServer` kept only the 1152x800 arrangement, so at 16:44
/// the 1280x800 display mirrored; 0.1.40 took that for its stored
/// arrangement failing, released it and refused new displays for 30
/// minutes. Now it is unmirrored and stored again, and kept. The third
/// size within 30 minutes, at 14:42, is released: that set flashed
/// twice already (`UNMIRRORS_PER_SET`).
const SIZES_LOG: &str = "\
2026-11-18 14:34:51.729 created display=262 unit=6 at=0,0 size=1280x800 serial=10001
2026-11-18 14:34:57.905 released display=262 unit=6 at=1728,-800 size=1280x800 quit
2026-11-18 14:35:01.084 created display=263 unit=6 at=1728,-800 size=1280x800 serial=10001
2026-11-18 14:35:03.419 released display=263 unit=6 at=1728,-800 size=1280x800 quit
2026-11-18 14:39:21.362 created display=264 unit=6 at=0,0 size=1200x800 serial=10001
2026-11-18 14:39:26.565 released display=264 unit=6 at=1728,-800 size=1200x800 quit
2026-11-18 14:39:28.465 created display=265 unit=6 at=1728,-800 size=1200x800 serial=10001
2026-11-18 14:39:30.765 released display=265 unit=6 at=1728,-800 size=1200x800 quit
2026-11-18 14:42:52.186 created display=266 unit=6 at=0,0 size=1152x800 serial=10001
2026-11-18 14:42:57.664 released display=266 unit=6 at=1728,-800 size=1152x800 quit
2026-11-18 14:42:59.566 created display=267 unit=6 at=1728,-800 size=1152x800 serial=10001
2026-11-18 14:43:01.814 released display=267 unit=6 at=1728,-800 size=1152x800 quit
2026-11-18 16:44:53.036 created display=273 unit=6 at=0,0 size=1280x800 serial=10001
";

#[test]
fn a_set_stored_at_another_size_since_is_unmirrored_again() {
    // As the plist held it before 14:34.
    let mut replay = Replay::new(store_of(&["builtin@1728x1117 closet@2560x1440"]));
    let mirrored: Vec<bool> = SIZES_LOG
        .lines()
        .filter(|l| !l.contains(" released "))
        .map(|l| {
            // Each display was released before the next was made.
            let mirrors = replay.line(l);
            let id = field(l, "display=");
            replay.ours.retain(|(d, _, _)| d.to_string() != id);
            mirrors
        })
        .collect();
    // Each new size flashed once and its repeat landed parked; 1152x800
    // was released and its repeat refused; as on the Mac the 1280x800
    // display mirrored again at 16:44, and was unmirrored.
    assert_eq!(mirrored, [true, false, true, false, true, false, true]);
    assert_eq!(
        replay.releases,
        ["builtin@1728x1117 closet@2560x1440 serial10001@1152x800"]
    );
    assert_eq!(replay.refused, 1);
    assert_eq!(
        replay.flashes.last().unwrap(),
        "builtin@1728x1117 closet@2560x1440 serial10001@1280x800"
    );
    // WindowServer and Agent Screen both hold that one arrangement.
    let set = "builtin closet serial10001";
    let last = replay.flashes.last().unwrap().clone();
    assert_eq!(replay.store.get(set), Some(&last));
    assert_eq!(replay.stored.sets.get(set).map(|s| &s.key), Some(&last));
    // And the same call again lands parked.
    let again = "2026-11-18 16:46:00.000 created display=274 unit=6 at=1728,-800 size=1280x800 serial=10001";
    assert!(!replay.line(again));
}

/// Agents asking for 1280x800 and 1600x1000 in turn, one display at a
/// time, with nothing else of Agent Screen's online, `serial` choosing
/// each display's serial; what each creation did.
fn alternate(serial: impl FnMut((u32, u32), u64) -> u32) -> (Vec<bool>, Replay) {
    in_turn(&[(1280, 800), (1600, 1000)].repeat(4), serial)
}

/// Displays of `sizes`, one a minute and one at a time, with nothing
/// else of Agent Screen's online, `serial` choosing each display's
/// serial; whether each mirrored.
fn in_turn(
    sizes: &[(u32, u32)],
    mut serial: impl FnMut((u32, u32), u64) -> u32,
) -> (Vec<bool>, Replay) {
    let mut replay = Replay::new(store_of(&["builtin@1728x1117 closet@2560x1440"]));
    let mut mirrored = Vec::new();
    for (i, &(w, h)) in sizes.iter().enumerate() {
        let at = 60 * i as u64;
        let line = format!(
            "2026-11-18 15:{:02}:00.000 created display={} unit=6 at=0,0 size={w}x{h} serial={}",
            i,
            300 + i,
            serial((w, h), at)
        );
        mirrored.push(replay.line(&line));
        replay
            .ours
            .retain(|&(d, _, _)| d != 300 + u32::try_from(i).unwrap());
    }
    (mirrored, replay)
}

/// Leases serials as the app does, from the e2e instance's first.
fn per_size() -> impl FnMut((u32, u32), u64) -> u32 {
    let mut sizes = crate::model::SerialSizes::default();
    move |size, at| {
        let serial = sizes.serial_for(10_001, &std::collections::BTreeSet::default(), size);
        sizes.leased(serial, size, at);
        serial
    }
}

#[test]
fn ten_new_sizes_in_a_row_flash_at_most_three_times() {
    // Each size its own serial, so its own set: only the instance's
    // count stops the flashes. The third landing is released, and the
    // refusal after it stops the rest.
    let sizes: Vec<(u32, u32)> = (0..10).map(|i| (1000 + 40 * i, 700)).collect();
    let (mirrored, replay) = in_turn(&sizes, per_size());
    assert!(
        replay.flashes.len() <= MIRRORS_PER_INSTANCE,
        "{:?}",
        replay.flashes
    );
    assert_eq!(
        mirrored,
        [
            true, true, true, false, false, false, false, false, false, false
        ]
    );
    assert_eq!(replay.releases.len(), 1);
    assert_eq!(replay.refused, 7);
}

#[test]
fn forgetting_a_set_keeps_the_instances_count() {
    let mut stored = StoredSets::new();
    let mut mirrors = RecentMirrors::new();
    let mut land = |stored: &mut StoredSets, key: &str, at: u64| {
        let set = stored.on_landing(key, at);
        let decision = OnLanding::after_checks::<()>(Ok(set), Ok(mirrors.on_landing(at)));
        mirrors.landed(at);
        match (set, decision) {
            (OnLanding::Release, _) => stored.forget(key),
            (_, OnLanding::Unmirror) => stored.stored(key, at),
            _ => {}
        }
        decision
    };
    let a = "builtin@1728x1117 serial10001@1280x800";
    let b = "builtin@1728x1117 serial10002@1600x1000";
    let c = "builtin@1728x1117 serial10003@1100x700";
    assert_eq!(land(&mut stored, a, 0), OnLanding::Unmirror);
    // The set's own rule releases a second; its set is forgotten.
    assert_eq!(land(&mut stored, a, 10), OnLanding::Release);
    assert!(!stored.sets.contains_key(&display_set(a)));
    // The instance still counts both: a third set is released too.
    assert_eq!(land(&mut stored, c, 20), OnLanding::Release);
    // 30 minutes after, the instance may unmirror again.
    assert_eq!(
        land(&mut stored, b, 20 + FRESH_STORE_SECS),
        OnLanding::Unmirror
    );
    let back = RecentMirrors::from_json(&mirrors.to_json()).unwrap();
    assert_eq!(back, mirrors);
    assert_eq!(RecentMirrors::from_json(&serde_json::json!({})), None);
}

#[test]
fn sizes_in_turn_flash_twice_then_refuse_or_never_with_a_serial_per_size() {
    // One serial for every size, as 0.1.40 leased them: each size
    // replaces the set's one arrangement, so each creation would flash.
    // The second unmirror of the set within 30 minutes is the last.
    let (mirrored, replay) = alternate(|_, _| 10_001);
    assert_eq!(&mirrored[..3], [true, true, true]);
    assert_eq!(replay.flashes.len(), 3);
    assert_eq!(replay.releases.len(), 1);
    assert_eq!(replay.refused, 5);

    // A serial per size: each size's set is stored once and lands
    // parked from then on.
    let (mirrored, replay) = alternate(per_size());
    assert_eq!(
        mirrored,
        [true, true, false, false, false, false, false, false]
    );
    assert!(replay.releases.is_empty());
}

#[test]
fn the_same_arrangement_mirroring_right_after_its_store_is_released() {
    let key = "builtin@1728x1117 closet@2560x1440 serial10001@1280x800";
    let mut stored = StoredSets::new();
    assert_eq!(stored.on_landing(key, 100), OnLanding::Unmirror);
    stored.stored(key, 100);
    // WindowServer didn't apply what Agent Screen just stored.
    assert_eq!(stored.on_landing(key, 160), OnLanding::Release);
    // Another size of the set was never stored: unmirrored.
    let other = "builtin@1728x1117 closet@2560x1440 serial10001@1200x800";
    assert_eq!(stored.on_landing(other, 160), OnLanding::Unmirror);
    // Long after, something else replaced it in between: stored again.
    assert_eq!(
        stored.on_landing(key, 100 + FRESH_STORE_SECS),
        OnLanding::Unmirror
    );
    stored.forget(key);
    assert_eq!(stored.on_landing(key, 160), OnLanding::Unmirror);
    // Two sizes of one set stored within 30 minutes: the next landing
    // of that set, at any size, is released; later it is unmirrored.
    stored.stored(key, 1000);
    stored.stored(other, 1100);
    let third = "builtin@1728x1117 closet@2560x1440 serial10001@1600x1000";
    assert_eq!(stored.on_landing(third, 1200), OnLanding::Release);
    assert_eq!(
        stored.on_landing(third, 1000 + FRESH_STORE_SECS),
        OnLanding::Unmirror
    );
    stored.stored(third, 1000 + FRESH_STORE_SECS);
    assert_eq!(
        stored.sets[&display_set(third)].unmirrors,
        [1100, 1000 + FRESH_STORE_SECS]
    );
    let mut guard = CreationGuard::new();
    guard.record(
        Outcome::Mirrored {
            unit: 6,
            online: 3,
            at: 100,
        },
        SESSION,
    );
    let why = guard.refusal(&BadUnits::new(), &now(&[0, 5], 100)).unwrap();
    assert!(why.contains("Do not retry create_display"), "{why}");
}

#[test]
fn stored_sets_survive_the_file_and_keep_the_newest() {
    let mut stored = StoredSets::new();
    for i in 0..(STORED_SETS_MAX as u64 + 3) {
        stored.stored(&format!("serial{i}@1280x800"), i);
    }
    assert_eq!(stored.sets.len(), STORED_SETS_MAX);
    assert!(!stored.sets.contains_key("serial0"));
    assert!(
        stored
            .sets
            .contains_key(&format!("serial{}", STORED_SETS_MAX + 2))
    );
    let back = StoredSets::from_json(&stored.to_json()).unwrap();
    assert_eq!(back, stored);
    // 0.1.40 wrote one entry per size: the newest of a set counts.
    let old = StoredSets::from_json(&serde_json::json!({"stored": [
        ["builtin@1728x1117 serial10001@1200x800", 2],
        ["builtin@1728x1117 serial10001@1152x800", 3],
        ["builtin@1728x1117 serial10001@1280x800", 1],
    ]}))
    .unwrap();
    assert_eq!(
        old.sets
            .values()
            .map(|s| (s.key.as_str(), s.unmirrors.clone()))
            .collect::<Vec<_>>(),
        [("builtin@1728x1117 serial10001@1152x800", vec![3])]
    );
    assert_eq!(
        StoredSets::from_json(&serde_json::json!({"stored": [["a"]]})),
        None
    );
    assert_eq!(StoredSets::from_json(&serde_json::json!({})), None);
}

fn user(id: u32, x: f64, mirrors: Option<u32>) -> UserBefore {
    UserBefore {
        id,
        origin: (x, 0.),
        mirrors,
    }
}

/// 2026-11-18 09:58:16: the built-in display (1) mirrored new display
/// 0x40, which macOS made main.
#[test]
fn a_built_in_display_mirroring_a_new_one_comes_back_with_its_mode() {
    let plan = unmirror_plan(&[user(1, 0., None)], &[(1, 0x40)], &[0x40]);
    assert_eq!(
        plan,
        UnmirrorPlan {
            unmirror: vec![1, 0x40],
            remirror: vec![],
            origins: vec![(1, (0., 0.))],
            modes: vec![1],
        }
    );
}

/// The user mirrors the built-in display (1) to a projector (3). macOS
/// adds new display 9 to that mirror set as its master: only 9 comes
/// out, 3 mirrors 1 again, and 3 keeps 1's origin and mode.
#[test]
fn a_mirror_the_user_chose_stays() {
    let before = [user(1, 0., None), user(3, 0., Some(1))];
    let plan = unmirror_plan(&before, &[(1, 9), (3, 9)], &[9]);
    assert_eq!(plan.unmirror, vec![1, 9]);
    assert_eq!(plan.remirror, vec![(3, 1)]);
    assert_eq!(plan.origins, vec![(1, (0., 0.))]);
    assert_eq!(plan.modes, vec![1]);
    // A new display that only mirrors the built-in leaves the user's
    // pair as it is.
    let plan = unmirror_plan(&before, &[(3, 1), (9, 1)], &[9]);
    assert_eq!(plan.unmirror, vec![9]);
    assert!(plan.remirror.is_empty());
    assert!(!plan.unmirror.contains(&1) && !plan.unmirror.contains(&3));
}

/// The mode a mirror leaves the built-in display at (1280x800 for new
/// display 9) is never what the plan keeps: every user display that
/// mirrored none gets its earlier mode back, mirrored or not now.
#[test]
fn every_user_display_of_its_own_gets_its_mode_back() {
    let before = [user(1, 0., None), user(2, 1728., None)];
    let plan = unmirror_plan(&before, &[(1, 9)], &[9]);
    assert_eq!(plan.modes, vec![1, 2]);
    assert_eq!(plan.origins, vec![(1, (0., 0.)), (2, (1728., 0.))]);
    assert_eq!(plan.unmirror, vec![1, 9]);
}

/// The key Agent Screen decides by while the built-in display mirrors
/// the new one is the key it stores once the mirror is off.
#[test]
fn the_key_decided_while_mirrored_is_the_key_stored_after() {
    let before = [(1, (1728, 1117)), (6, (2560, 1440))];
    let mirrored = [
        (1, "builtin".to_string(), (1280, 800)),
        (6, "closet".to_string(), (2560, 1440)),
        (9, "serial10001".to_string(), (1280, 800)),
    ];
    let unmirrored = [
        (1, "builtin".to_string(), (1728, 1117)),
        (6, "closet".to_string(), (2560, 1440)),
        (9, "serial10001".to_string(), (1280, 800)),
    ];
    let decided = arrangement_key_before(&mirrored, &before);
    assert_eq!(decided, arrangement_key_before(&unmirrored, &[]));
    assert_eq!(
        decided,
        "builtin@1728x1117 closet@2560x1440 serial10001@1280x800"
    );
    // Read without the sizes from before, the mirrored set is another.
    assert_ne!(arrangement_key_before(&mirrored, &[]), decided);
}
