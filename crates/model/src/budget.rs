//! Limits on adding virtual displays. Each display added is a
//! reconfiguration every app on the Mac handles, and while it is connected
//! `ColorSync` answers more requests (ADR 0009). Two rules keep that in
//! bounds: agents get `limit` new displays per `window`, and no display is
//! added once `WindowServer`'s color request would take longer than
//! `BUDGET_MS`.

use crate::arrangement::OldSide;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The longest an answer to `WindowServer`'s color request may take, against
/// its 50 ms limit (ADR 0009).
pub const BUDGET_MS: f64 = 40.0;

/// A sliding count of displays made new.
#[derive(Debug)]
pub struct MadeLimit {
    made: VecDeque<Instant>,
    limit: usize,
    window: Duration,
}

impl MadeLimit {
    pub fn new(limit: usize, window: Duration) -> Self {
        Self {
            made: VecDeque::new(),
            limit,
            window,
        }
    }

    /// Whether one more display may be made at `now`; otherwise how long
    /// until one may. `limit` overrides the limit given at `new`.
    pub fn allows(&mut self, now: Instant, limit: Option<usize>) -> Result<(), Duration> {
        while self
            .made
            .front()
            .is_some_and(|t| now.saturating_duration_since(*t) > self.window)
        {
            self.made.pop_front();
        }
        if self.made.len() < limit.unwrap_or(self.limit) {
            return Ok(());
        }
        let oldest = self.made.front().copied().unwrap_or(now);
        Err(self
            .window
            .saturating_sub(now.saturating_duration_since(oldest)))
    }

    /// A display was made new at `now`.
    pub fn record(&mut self, now: Instant) {
        self.made.push_back(now);
    }
}

/// What `ColorSync` keeps, as the last helper run or count found it.
#[derive(Clone, Copy, Debug)]
pub struct ColorState {
    /// Display records `ColorSync` keeps; `None` till first counted.
    pub records: Option<usize>,
    /// The helper is set up, which makes each record cheaper to look up.
    pub helper_ready: bool,
}

impl ColorState {
    /// How long `WindowServer`'s color request takes with `online` displays,
    /// in ms.
    pub fn request_ms(&self, online: usize) -> f64 {
        let per_record = if self.helper_ready { 0.05 } else { 0.2 };
        let count = |n: usize| f64::from(u32::try_from(n).unwrap_or(u32::MAX));
        let records = count(self.records.unwrap_or(0));
        count(online) * (1.0 + records * per_record)
    }

    /// Whether a display may be added to `online` displays, of which
    /// `retiring` ended displays waiting to go and `spares` spares can be
    /// released. Retiring ones go first: no agent waits for them.
    pub fn allows(&self, online: usize, retiring: usize, spares: usize) -> Budget {
        // Till counted, no guess refuses a display.
        if self.records.is_none() {
            return Budget::Allow;
        }
        let with_one_more = online + 1;
        if self.request_ms(with_one_more) <= BUDGET_MS {
            return Budget::Allow;
        }
        let fits = |released: usize| {
            released > 0 && self.request_ms(with_one_more.saturating_sub(released)) <= BUDGET_MS
        };
        if fits(retiring) {
            return Budget::Release { spares: false };
        }
        if fits(retiring + spares) {
            return Budget::Release { spares: true };
        }
        Budget::Refuse
    }

    /// The displays to release for one display more with `online`
    /// online, among the ended ones in `retiring` and the `spares`. A
    /// display `old` keeps frozen on the old side is never released and
    /// frees nothing (ADR 0026); a refusal says which of them would have
    /// made room.
    pub fn release_for_one_more(
        &self,
        online: usize,
        retiring: &[u32],
        spares: &[u32],
        old: &OldSide,
    ) -> Result<Vec<u32>, Refused> {
        let split = |ids: &[u32]| -> (Vec<u32>, Vec<u32>) {
            ids.iter().copied().partition(|&id| !old.frozen(id))
        };
        let ((free_retiring, held_retiring), (free_spares, held_spares)) =
            (split(retiring), split(spares));
        match self.allows(online, free_retiring.len(), free_spares.len()) {
            Budget::Allow => Ok(Vec::new()),
            Budget::Release { spares: false } => Ok(free_retiring),
            Budget::Release { spares: true } => Ok([free_retiring, free_spares].concat()),
            Budget::Refuse => {
                let would_fit = self.allows(online, retiring.len(), spares.len()) != Budget::Refuse;
                Err(Refused {
                    held: if would_fit {
                        [held_retiring, held_spares].concat()
                    } else {
                        Vec::new()
                    },
                })
            }
        }
    }
}

/// One display more was refused (`ColorState::release_for_one_more`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Refused {
    /// The ended displays and spares frozen on the old side whose release
    /// would have made room. Empty when even they would not.
    pub held: Vec<u32>,
}

/// Why a display keeps the old side frozen, as a refusal tells an agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keeps {
    /// A session uses it: that session can end it.
    Session,
    /// A Review Display: only the user decides where its windows go.
    Review,
}

/// A display that keeps the old side frozen, with the label the user knows
/// it by.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Keeper {
    pub id: u32,
    pub label: String,
    pub keeps: Keeps,
}

/// What an agent reads when the color budget refuses its display, with
/// `online` displays online. When frozen displays would have made room
/// (`refused.held`), it names each of the `keepers` that hold them there and
/// what ends that: a Review Display nobody finishes would otherwise refuse
/// displays for good with nothing an agent could do about it. English only:
/// agents read it.
pub fn refusal(online: usize, refused: &Refused, keepers: &[Keeper]) -> String {
    let why = format!(
        "This Mac has {online} displays online, and with another, macOS would take longer than it allows to look up their color profiles on every display change, so every app would stutter."
    );
    let own = "Keep working on a display you have, or end one you no longer need with end_display.";
    if refused.held.is_empty() {
        return format!("{why} {own}");
    }
    let held = match refused.held.len() {
        1 => "1 unused Agent Display would make room, but it waits".to_string(),
        n => format!("{n} unused Agent Displays would make room, but they wait"),
    };
    let steps: Vec<String> = keepers
        .iter()
        .map(|k| match k.keeps {
            Keeps::Session => format!(
                "end display {} (\"{}\") with end_display if it is yours",
                k.id, k.label
            ),
            Keeps::Review => format!(
                "ask the user to finish reviewing display {} (\"{}\") in Agent Screen",
                k.id, k.label
            ),
        })
        .collect();
    let free = if steps.is_empty() {
        "Agent Screen makes that room itself once the user is idle: call create_display again in a minute."
            .to_string()
    } else {
        format!("To make that room, {}.", steps.join(", and "))
    };
    format!(
        "{why} {held} on the side of the user's screens that Agent Displays parked on before the user changed it, until no display there is in use. {free} {own}"
    )
}

/// The displays being made. A new display passes the budget well before
/// macOS has it online: macOS takes 300 to 500 ms to make one, and the
/// displays asked for meanwhile wait their turn. Counting only displays
/// online let parallel `create_display` calls each find room for one more,
/// and pass the budget together (#477). Each display being made holds a
/// `Slot`, keyed by its serial, until its creation returns, made or not.
#[derive(Clone, Debug, Default)]
pub struct Making(Arc<Mutex<Vec<u32>>>);

impl Making {
    /// Hold a place for the display with `serial` till the slot drops.
    pub fn reserve(&self, serial: u32) -> Slot {
        self.held().push(serial);
        Slot {
            making: self.clone(),
            serial,
        }
    }

    /// The displays a new one is added to: the `online` ones, of which
    /// Agent Screen's have `online_serials`, and each display being made
    /// that isn't online yet. One already online counts once.
    pub fn counted(&self, online: usize, online_serials: &[u32]) -> usize {
        let pending = self
            .held()
            .iter()
            .filter(|serial| !online_serials.contains(serial))
            .count();
        online + pending
    }

    fn held(&self) -> std::sync::MutexGuard<'_, Vec<u32>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// A display's place among those being made (`Making::reserve`). It goes
/// when dropped: once the display is online, or its creation failed.
#[derive(Debug)]
pub struct Slot {
    making: Making,
    serial: u32,
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut held = self.making.held();
        if let Some(at) = held.iter().position(|&s| s == self.serial) {
            held.swap_remove(at);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Budget {
    Allow,
    /// Allowed once every retiring display is released, and every spare
    /// too when `spares`.
    Release {
        spares: bool,
    },
    Refuse,
}

#[cfg(test)]
#[expect(clippy::float_cmp, reason = "exact float equality in budget tests")]
mod tests {
    use super::*;

    const WINDOW: Duration = Duration::from_secs(600);

    #[test]
    fn made_limit_allows_up_to_the_limit() {
        let start = Instant::now();
        let mut limit = MadeLimit::new(3, WINDOW);
        for i in 0..3 {
            let at = start + Duration::from_secs(i);
            assert_eq!(limit.allows(at, None), Ok(()));
            limit.record(at);
        }
        let at = start + Duration::from_secs(100);
        assert_eq!(limit.allows(at, None), Err(Duration::from_secs(500)));
    }

    #[test]
    fn made_limit_frees_a_slot_once_the_oldest_leaves_the_window() {
        let start = Instant::now();
        let mut limit = MadeLimit::new(2, WINDOW);
        limit.record(start);
        limit.record(start + Duration::from_secs(300));
        assert!(
            limit
                .allows(start + Duration::from_secs(600), None)
                .is_err()
        );
        assert_eq!(limit.allows(start + Duration::from_secs(601), None), Ok(()));
        limit.record(start + Duration::from_secs(601));
        assert_eq!(
            limit.allows(start + Duration::from_secs(700), None),
            Err(Duration::from_secs(200))
        );
    }

    #[test]
    fn made_limit_takes_an_override() {
        let start = Instant::now();
        let mut limit = MadeLimit::new(1, WINDOW);
        limit.record(start);
        assert!(limit.allows(start, None).is_err());
        assert_eq!(limit.allows(start, Some(12)), Ok(()));
    }

    #[test]
    fn color_budget_allows_before_the_first_count() {
        let state = ColorState {
            records: None,
            helper_ready: false,
        };
        assert_eq!(state.allows(100, 0, 0), Budget::Allow);
    }

    #[test]
    fn color_budget_allows_while_in_time() {
        // 4 displays, 10 records, no helper: 4 * (1 + 2) = 12 ms.
        let state = ColorState {
            records: Some(10),
            helper_ready: false,
        };
        assert_eq!(state.request_ms(4), 12.0);
        assert_eq!(state.allows(3, 0, 0), Budget::Allow);
    }

    #[test]
    fn color_budget_releases_spares_when_that_is_enough() {
        // 100 records, no helper: 21 ms a display, so 1 fits and 2 don't.
        let state = ColorState {
            records: Some(100),
            helper_ready: false,
        };
        assert_eq!(state.allows(1, 0, 0), Budget::Refuse);
        assert_eq!(state.allows(1, 0, 1), Budget::Release { spares: true });
    }

    /// Displays agents already ended used to cost the budget with nothing
    /// to release them, and `create_display` was refused (#286).
    #[test]
    fn color_budget_releases_retiring_displays_first() {
        // 100 records, no helper: 21 ms a display, so 1 fits and 2 don't.
        let state = ColorState {
            records: Some(100),
            helper_ready: false,
        };
        assert_eq!(state.allows(1, 1, 0), Budget::Release { spares: false });
        assert_eq!(state.allows(1, 1, 1), Budget::Release { spares: false });
        assert_eq!(state.allows(2, 1, 1), Budget::Release { spares: true });
        assert_eq!(state.allows(3, 1, 1), Budget::Refuse);
    }

    #[test]
    fn color_budget_refuses_when_spares_are_not_enough() {
        let state = ColorState {
            records: Some(100),
            helper_ready: false,
        };
        assert_eq!(state.allows(3, 0, 1), Budget::Refuse);
    }

    #[test]
    fn helper_makes_records_cheaper() {
        // 100 records: 21 ms a display without the helper, 6 ms with it.
        let without = ColorState {
            records: Some(100),
            helper_ready: false,
        };
        let with = ColorState {
            helper_ready: true,
            ..without
        };
        assert_eq!(without.allows(2, 0, 0), Budget::Refuse);
        assert_eq!(with.allows(2, 0, 0), Budget::Allow);
    }

    #[test]
    fn color_budget_never_releases_a_frozen_display() {
        use crate::arrangement::{Role, Screen, Side};
        use crate::model::Rect;
        // After a switch to the left, 20 holds a session on the right; the
        // ended 21 and the spare 22 beside it are frozen with it. 30 is a
        // spare on the new side.
        let ours = |id, x, y, order| Screen {
            id,
            rect: Rect::new(x, y, 1280., 800.),
            role: Role::Ours { order },
        };
        let screens = [
            Screen {
                id: 1,
                rect: Rect::new(0., 0., 2560., 1440.),
                role: Role::User,
            },
            ours(20, 2560., -800., 1),
            ours(21, 3840., -800., 2),
            ours(22, 2560., -1600., 3),
            ours(30, -1280., -800., 4),
        ];
        let old = OldSide::new(&screens, Side::Left, &[20], &[]);
        // 100 records, no helper: 21 ms a display, so 1 fits and 2 don't.
        let state = ColorState {
            records: Some(100),
            helper_ready: false,
        };
        // Five online: freeing the frozen two would not be enough anyway.
        assert_eq!(
            state.release_for_one_more(5, &[21], &[22, 30], &old),
            Err(Refused::default())
        );
        // One online: 30 alone makes room; 21 and 22 stay.
        assert_eq!(
            state.release_for_one_more(1, &[21], &[22, 30], &old),
            Ok(vec![30])
        );
        // Only frozen ones to release: refused, never released, and the
        // refusal says they would have made room.
        assert_eq!(
            state.release_for_one_more(1, &[21], &[22], &old),
            Err(Refused { held: vec![21, 22] })
        );
        // Once nothing on the old side is busy, they go as before.
        let thawed = OldSide::new(&screens, Side::Left, &[], &[]);
        assert_eq!(
            state.release_for_one_more(1, &[21], &[22], &thawed),
            Ok(vec![21])
        );
        assert_eq!(
            state.release_for_one_more(1, &[], &[], &old),
            Err(Refused::default())
        );
    }

    #[test]
    fn a_refusal_at_the_budget_boundary_names_what_holds_the_room() {
        use crate::arrangement::{Role, Screen, Side};
        use crate::model::Rect;
        let ours = |id, x, y, order| Screen {
            id,
            rect: Rect::new(x, y, 1280., 800.),
            role: Role::Ours { order },
        };
        // The user switched to the left. On the right, 20 is a Review
        // Display the user has not finished, and the spare 22 beside it is
        // frozen with it. 30 has a session on the left.
        let screens = [
            Screen {
                id: 1,
                rect: Rect::new(0., 0., 2560., 1440.),
                role: Role::User,
            },
            ours(20, 2560., -800., 1),
            ours(22, 3840., -800., 2),
            ours(30, -1280., -800., 3),
        ];
        let old = OldSide::new(&screens, Side::Left, &[20, 30], &[]);
        // 45 records, no helper: 10 ms a display against 40 ms. The four
        // online fit exactly; a fifth doesn't, unless one goes first.
        let state = ColorState {
            records: Some(45),
            helper_ready: false,
        };
        assert_eq!(state.request_ms(4), BUDGET_MS);
        assert!(state.request_ms(5) > BUDGET_MS);
        // Releasing the spare 22 would make the room, as it did before the
        // freeze. It stays, and the refusal carries it.
        assert_eq!(
            state.allows(4, 0, 1),
            Budget::Release { spares: true },
            "without the freeze the spare goes and the display is made"
        );
        let refused = state
            .release_for_one_more(4, &[], &[22], &old)
            .expect_err("the frozen spare is not released");
        assert_eq!(refused, Refused { held: vec![22] });
        // The agent hears which display to have finished, by its handle.
        assert_eq!(old.busy_ids(), vec![20]);
        let text = refusal(
            4,
            &refused,
            &[Keeper {
                id: 20,
                label: "Claude · build".into(),
                keeps: Keeps::Review,
            }],
        );
        assert!(
            text.contains(
                "ask the user to finish reviewing display 20 (\"Claude · build\") in Agent Screen"
            ),
            "{text}"
        );
        assert!(text.contains("1 unused Agent Display would make room"));
        assert!(text.contains("end one you no longer need with end_display"));
        assert!(
            text.replace("Claude · build", "").is_ascii(),
            "English only: {text}"
        );
        // The user finishes the review: 20 is gone, 22 thaws and makes room.
        let left = [screens[0], screens[2], screens[3]];
        let after = OldSide::new(&left, Side::Left, &[30], &[]);
        assert!(!after.frozen(22));
        assert_eq!(
            state.release_for_one_more(3, &[], &[22], &after),
            Ok(Vec::new())
        );
        assert_eq!(
            state.release_for_one_more(4, &[], &[22], &after),
            Ok(vec![22])
        );
    }

    #[test]
    fn a_refusal_names_each_keeper_and_what_ends_it() {
        let held = Refused { held: vec![21, 22] };
        let text = refusal(
            6,
            &held,
            &[
                Keeper {
                    id: 20,
                    label: "Codex · docs".into(),
                    keeps: Keeps::Session,
                },
                Keeper {
                    id: 23,
                    label: "Claude · build".into(),
                    keeps: Keeps::Review,
                },
            ],
        );
        assert!(text.starts_with("This Mac has 6 displays online"));
        assert!(text.contains("2 unused Agent Displays would make room, but they wait"));
        assert!(text.contains(
            "To make that room, end display 20 (\"Codex · docs\") with end_display if it is yours, and ask the user to finish reviewing display 23 (\"Claude · build\") in Agent Screen."
        ));
        // Only stray windows, or nothing counted yet, keep the side: no
        // display to name, and Agent Screen releases it by itself.
        let text = refusal(6, &held, &[]);
        assert!(text.contains("call create_display again in a minute"));
        // Nothing frozen would have helped: the refusal is as it was.
        assert_eq!(
            refusal(6, &Refused::default(), &[]),
            "This Mac has 6 displays online, and with another, macOS would take longer than it allows to look up their color profiles on every display change, so every app would stutter. Keep working on a display you have, or end one you no longer need with end_display."
        );
    }

    /// 45 records, no helper: 10 ms a display, so 4 displays online fit
    /// and a fifth doesn't.
    fn four_fit() -> ColorState {
        ColorState {
            records: Some(45),
            helper_ready: false,
        }
    }

    /// Parallel `create_display` calls each passed the budget before any
    /// of their displays was online, and a run ended with 10 Agent Displays
    /// plus the main screen (#477).
    #[test]
    fn displays_being_made_count_toward_the_budget() {
        let state = four_fit();
        let making = Making::default();
        // The main screen alone: 3 Agent Displays fit beside it.
        let slots: Vec<Slot> = (1..=3)
            .map(|serial| {
                assert_eq!(state.allows(making.counted(1, &[]), 0, 0), Budget::Allow);
                making.reserve(serial)
            })
            .collect();
        assert_eq!(making.counted(1, &[]), 4);
        assert_eq!(state.allows(making.counted(1, &[]), 0, 0), Budget::Refuse);
        drop(slots);
        assert_eq!(making.counted(1, &[]), 1);
    }

    /// The limit counts every display online, the main screen included.
    #[test]
    fn the_main_screen_counts_toward_the_budget() {
        let state = four_fit();
        let making = Making::default();
        let _first = making.reserve(1);
        let _second = making.reserve(2);
        // Main screen plus two being made: one more fits.
        assert_eq!(state.allows(making.counted(1, &[]), 0, 0), Budget::Allow);
        // With a second user screen it doesn't.
        assert_eq!(state.allows(making.counted(2, &[]), 0, 0), Budget::Refuse);
    }

    #[test]
    fn a_failed_creation_releases_its_slot() {
        let state = four_fit();
        let making = Making::default();
        let _held: Vec<Slot> = (1..=2).map(|serial| making.reserve(serial)).collect();
        let failed = making.reserve(3);
        assert_eq!(state.allows(making.counted(1, &[]), 0, 0), Budget::Refuse);
        // macOS made nothing; the slot goes with the attempt.
        drop(failed);
        assert_eq!(making.counted(1, &[]), 3);
        assert_eq!(state.allows(making.counted(1, &[]), 0, 0), Budget::Allow);
    }

    /// macOS lists a display before its creation returns: it counts once.
    #[test]
    fn a_display_online_while_being_made_counts_once() {
        let making = Making::default();
        let _slot = making.reserve(7);
        assert_eq!(making.counted(1, &[]), 2);
        assert_eq!(making.counted(2, &[7]), 2);
        // Another instance's display, of another serial, counts on its own.
        assert_eq!(making.counted(3, &[10_007]), 4);
    }

    #[test]
    fn reservations_from_many_threads_all_count_and_all_release() {
        let making = Making::default();
        let barrier = Arc::new(std::sync::Barrier::new(10));
        let threads: Vec<_> = (0..10u32)
            .map(|serial| {
                let (making, barrier) = (making.clone(), barrier.clone());
                std::thread::spawn(move || {
                    let slot = making.reserve(serial);
                    barrier.wait();
                    let seen = making.counted(1, &[]);
                    barrier.wait();
                    drop(slot);
                    seen
                })
            })
            .collect();
        for thread in threads {
            assert_eq!(thread.join().ok(), Some(11));
        }
        assert_eq!(making.counted(1, &[]), 1);
    }
}
