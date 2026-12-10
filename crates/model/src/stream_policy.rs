//! Pure tier fallback, promotion, retry, and stale-generation policy for phone
//! video streams. Nothing here touches the OS.

use std::time::Duration;

/// Delay before retrying tier 0 while degraded on a lower tier, or after every
/// tier has failed.
pub const TIER_RETRY_INTERVAL: Duration = Duration::from_secs(15);

/// Events driven into [`TierPolicy::step`] by the stream supervisor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TierEvent {
    /// Begin streaming from tier 0 (no-op if already running or unavailable).
    Start,
    /// Periodic clock tick driving 15 s promotion and unavailable backoff.
    Tick,
    /// The transport opened under `generation` delivered a frame / is live.
    Live { generation: u64 },
    /// The transport opened under `generation` failed to open or ended.
    Fault { generation: u64 },
    /// Explicit retry (user action or device recovery): clear backoff and open
    /// tier 0 immediately.
    Retry,
    /// Non-disruptive promotion probe of tier 0 while running live on a lower
    /// tier (for example, Peek -> Viewer upgrade while Camera permission is
    /// pending).
    PromoteNow,
    /// Subscribers cleared or phone unavailable: return to idle and invalidate
    /// every previous generation.
    Stop,
}

/// Action the supervisor should perform after [`TierPolicy::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TierAction {
    /// No transport lifecycle change needed.
    None,
    /// Open `tier` as the active transport under `generation` (replacing any
    /// previous transport).
    Open { tier: usize, generation: u64 },
    /// Probe tier 0 under `generation` while keeping the active lower-tier
    /// transport running seamlessly until the probe becomes live.
    Promote { tier: usize, generation: u64 },
    /// The promotion probe under `generation` became live; swap it into the
    /// active slot and drop the replaced lower-tier transport.
    CommitPromotion { tier: usize, generation: u64 },
    /// The active lower-tier transport faulted while a tier 0 promotion probe
    /// is already running; drop the dead active transport and wait on
    /// `probe_generation`.
    DropActiveKeepProbe { probe_generation: u64 },
    /// Every tier has failed; surface an unavailable notice and wait
    /// `retry_in` (or an explicit [`TierEvent::Retry`]) before trying tier 0
    /// again.
    Unavailable { retry_in: Duration },
}

/// Snapshot of [`TierPolicy`]'s current lifecycle state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TierState {
    /// Not started, stopped, or route has zero tiers.
    Idle,
    /// Opening or starting `tier` with no active fallback transport.
    Opening { tier: usize, generation: u64 },
    /// `tier` is live; when `tier > 0`, `promote_at` schedules the next tier 0
    /// promotion probe.
    Live {
        tier: usize,
        generation: u64,
        promote_at: Option<Duration>,
    },
    /// Running live on `active_tier > 0` while probing tier 0 under
    /// `probe_gen`.
    Promoting {
        active_tier: usize,
        active_gen: u64,
        probe_gen: u64,
    },
    /// Every tier failed; retrying from tier 0 at `retry_at`.
    Unavailable { retry_at: Duration },
}

/// Pure state machine managing ordered stream tiers (`0..tiers`):
///
/// - Opens tier `0` first.
/// - On a matching-generation fault, opens `tier + 1` immediately.
/// - While running on a lower tier (`tier > 0`), probes tier `0` every
///   [`TIER_RETRY_INTERVAL`] (15 s) without interrupting the lower tier, and
///   retries tier `0` immediately on [`TierEvent::Retry`].
/// - When every tier has failed, emits [`TierAction::Unavailable`] and waits
///   15 s (or explicit [`TierEvent::Retry`]) before retrying from tier `0`.
/// - Ignores events carrying stale generations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TierPolicy {
    tiers: usize,
    next_gen: u64,
    state: TierState,
    tier0_failed_at: Option<Duration>,
}

impl TierPolicy {
    pub fn new(tiers: usize) -> Self {
        Self {
            tiers,
            next_gen: 1,
            state: TierState::Idle,
            tier0_failed_at: None,
        }
    }

    pub fn tiers(&self) -> usize {
        self.tiers
    }

    pub fn state(&self) -> TierState {
        self.state
    }

    /// Currently active tier index (`Some(0..tiers)`) when opening, live, or
    /// promoting while a lower tier stays live.
    pub fn active_tier(&self) -> Option<usize> {
        match self.state {
            TierState::Opening { tier, .. } | TierState::Live { tier, .. } => Some(tier),
            TierState::Promoting { active_tier, .. } => Some(active_tier),
            TierState::Idle | TierState::Unavailable { .. } => None,
        }
    }

    /// Whether the policy is currently running on a lower (fallback) tier.
    pub fn is_degraded(&self) -> bool {
        self.active_tier().is_some_and(|t| t > 0)
    }

    /// Whether every tier has failed and the policy is waiting for backoff.
    pub fn is_unavailable(&self) -> bool {
        matches!(self.state, TierState::Unavailable { .. })
    }

    /// Next scheduled timer deadline (promotion or unavailable retry), if any.
    pub fn next_deadline(&self) -> Option<Duration> {
        match self.state {
            TierState::Live { promote_at, .. } => promote_at,
            TierState::Unavailable { retry_at } => Some(retry_at),
            TierState::Idle | TierState::Opening { .. } | TierState::Promoting { .. } => None,
        }
    }

    /// Convenience wrapper for `self.step(TierEvent::Retry, now)`.
    pub fn retry(&mut self, now: Duration) -> TierAction {
        self.step(TierEvent::Retry, now)
    }

    fn alloc_gen(&mut self) -> u64 {
        let g = self.next_gen;
        self.next_gen = self.next_gen.wrapping_add(1).max(1);
        g
    }

    fn open_tier0(&mut self) -> TierAction {
        if self.tiers == 0 {
            self.state = TierState::Idle;
            self.tier0_failed_at = None;
            return TierAction::None;
        }
        let generation = self.alloc_gen();
        self.tier0_failed_at = None;
        self.state = TierState::Opening {
            tier: 0,
            generation,
        };
        TierAction::Open {
            tier: 0,
            generation,
        }
    }

    pub fn step(&mut self, event: TierEvent, now: Duration) -> TierAction {
        match event {
            TierEvent::Start => {
                if self.tiers == 0 || self.state != TierState::Idle {
                    return TierAction::None;
                }
                self.open_tier0()
            }
            TierEvent::Retry => self.open_tier0(),
            TierEvent::Stop => {
                let _ = self.alloc_gen();
                self.tier0_failed_at = None;
                self.state = TierState::Idle;
                TierAction::None
            }
            TierEvent::PromoteNow => match self.state {
                TierState::Live {
                    tier, generation, ..
                } if tier > 0 && self.tiers > 0 => {
                    let probe_gen = self.alloc_gen();
                    self.state = TierState::Promoting {
                        active_tier: tier,
                        active_gen: generation,
                        probe_gen,
                    };
                    TierAction::Promote {
                        tier: 0,
                        generation: probe_gen,
                    }
                }
                _ => TierAction::None,
            },
            TierEvent::Live { generation: ev_gen } => match self.state {
                TierState::Opening { tier, generation } if ev_gen == generation => {
                    if tier == 0 {
                        self.tier0_failed_at = None;
                        self.state = TierState::Live {
                            tier: 0,
                            generation,
                            promote_at: None,
                        };
                    } else {
                        let base = self.tier0_failed_at.unwrap_or(now);
                        let promote_at = base.saturating_add(TIER_RETRY_INTERVAL);
                        self.state = TierState::Live {
                            tier,
                            generation,
                            promote_at: Some(promote_at),
                        };
                    }
                    TierAction::None
                }
                TierState::Promoting { probe_gen, .. } if ev_gen == probe_gen => {
                    self.tier0_failed_at = None;
                    self.state = TierState::Live {
                        tier: 0,
                        generation: probe_gen,
                        promote_at: None,
                    };
                    TierAction::CommitPromotion {
                        tier: 0,
                        generation: probe_gen,
                    }
                }
                // Idempotent if already live on the active generation; ignored
                // for any stale generation.
                _ => TierAction::None,
            },
            TierEvent::Fault { generation: ev_gen } => match self.state {
                TierState::Opening { tier, generation }
                | TierState::Live {
                    tier, generation, ..
                } if ev_gen == generation => {
                    if tier == 0 {
                        self.tier0_failed_at = Some(now);
                    }
                    let next_tier = tier + 1;
                    if next_tier < self.tiers {
                        let next_gen = self.alloc_gen();
                        self.state = TierState::Opening {
                            tier: next_tier,
                            generation: next_gen,
                        };
                        TierAction::Open {
                            tier: next_tier,
                            generation: next_gen,
                        }
                    } else {
                        let _ = self.alloc_gen();
                        let retry_at = now.saturating_add(TIER_RETRY_INTERVAL);
                        self.state = TierState::Unavailable { retry_at };
                        TierAction::Unavailable {
                            retry_in: TIER_RETRY_INTERVAL,
                        }
                    }
                }
                TierState::Promoting {
                    active_tier,
                    active_gen,
                    probe_gen,
                } if ev_gen == probe_gen => {
                    self.tier0_failed_at = Some(now);
                    let promote_at = now.saturating_add(TIER_RETRY_INTERVAL);
                    self.state = TierState::Live {
                        tier: active_tier,
                        generation: active_gen,
                        promote_at: Some(promote_at),
                    };
                    TierAction::None
                }
                TierState::Promoting {
                    active_gen,
                    probe_gen,
                    ..
                } if ev_gen == active_gen => {
                    self.state = TierState::Opening {
                        tier: 0,
                        generation: probe_gen,
                    };
                    TierAction::DropActiveKeepProbe {
                        probe_generation: probe_gen,
                    }
                }
                // Stale generation or not running: ignore cleanly.
                _ => TierAction::None,
            },
            TierEvent::Tick => match self.state {
                TierState::Live {
                    tier,
                    generation,
                    promote_at: Some(at),
                } if tier > 0 && now >= at => {
                    let probe_gen = self.alloc_gen();
                    self.state = TierState::Promoting {
                        active_tier: tier,
                        active_gen: generation,
                        probe_gen,
                    };
                    TierAction::Promote {
                        tier: 0,
                        generation: probe_gen,
                    }
                }
                TierState::Unavailable { retry_at } if now >= retry_at => self.open_tier0(),
                _ => TierAction::None,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(secs: u64) -> Duration {
        Duration::from_secs(secs)
    }

    fn ms(millis: u64) -> Duration {
        Duration::from_millis(millis)
    }

    #[test]
    fn normal_tier0_opens_goes_live_and_never_promotes() {
        let mut policy = TierPolicy::new(2);
        assert_eq!(policy.state(), TierState::Idle);
        assert_eq!(policy.active_tier(), None);
        assert!(!policy.is_degraded());

        let steps = [
            (
                TierEvent::Start,
                s(0),
                TierAction::Open {
                    tier: 0,
                    generation: 1,
                },
            ),
            (TierEvent::Start, s(1), TierAction::None),
            (TierEvent::Live { generation: 1 }, s(1), TierAction::None),
            (TierEvent::Tick, s(16), TierAction::None),
            (TierEvent::Tick, s(60), TierAction::None),
            (TierEvent::PromoteNow, s(61), TierAction::None),
        ];
        for (ev, now, want) in steps {
            assert_eq!(policy.step(ev, now), want, "event {ev:?} at {now:?}");
        }
        assert_eq!(
            policy.state(),
            TierState::Live {
                tier: 0,
                generation: 1,
                promote_at: None,
            }
        );
        assert_eq!(policy.active_tier(), Some(0));
        assert!(!policy.is_degraded());
        assert_eq!(policy.next_deadline(), None);
    }

    #[test]
    fn fault_falls_back_immediately_across_tiers_until_unavailable() {
        let mut policy = TierPolicy::new(3);
        let table = [
            (
                TierEvent::Start,
                s(0),
                TierAction::Open {
                    tier: 0,
                    generation: 1,
                },
            ),
            (
                TierEvent::Fault { generation: 1 },
                s(0),
                TierAction::Open {
                    tier: 1,
                    generation: 2,
                },
            ),
            (
                TierEvent::Fault { generation: 2 },
                s(1),
                TierAction::Open {
                    tier: 2,
                    generation: 3,
                },
            ),
            (
                TierEvent::Fault { generation: 3 },
                s(2),
                TierAction::Unavailable {
                    retry_in: TIER_RETRY_INTERVAL,
                },
            ),
        ];
        for (ev, now, want) in table {
            assert_eq!(policy.step(ev, now), want, "event {ev:?} at {now:?}");
        }
        assert!(policy.is_unavailable());
        assert_eq!(policy.active_tier(), None);
        assert_eq!(policy.next_deadline(), Some(s(17)));
    }

    #[test]
    fn lower_tier_promotes_every_15s_and_commits_on_live_or_keeps_fallback_on_fault() {
        let mut policy = TierPolicy::new(2);
        assert_eq!(
            policy.step(TierEvent::Start, s(0)),
            TierAction::Open {
                tier: 0,
                generation: 1
            }
        );
        // Tier 0 faults at t=1s -> tier 1 opens immediately.
        assert_eq!(
            policy.step(TierEvent::Fault { generation: 1 }, s(1)),
            TierAction::Open {
                tier: 1,
                generation: 2
            }
        );
        assert!(policy.is_degraded());
        // Tier 1 becomes live at t=2s -> promotion scheduled for t=1s+15s=16s.
        assert_eq!(
            policy.step(TierEvent::Live { generation: 2 }, s(2)),
            TierAction::None
        );
        assert_eq!(policy.next_deadline(), Some(s(16)));

        // Just before 15 s elapsed: no promotion yet.
        assert_eq!(policy.step(TierEvent::Tick, ms(15_999)), TierAction::None);

        // At 15 s (t=16s): probe tier 0 while keeping tier 1 active.
        assert_eq!(
            policy.step(TierEvent::Tick, s(16)),
            TierAction::Promote {
                tier: 0,
                generation: 3
            }
        );
        assert_eq!(policy.active_tier(), Some(1));

        // Duplicate tick while probe is in flight does not spawn a second probe.
        assert_eq!(policy.step(TierEvent::Tick, s(17)), TierAction::None);

        // Probe faults at t=17s: stay live on tier 1 and schedule next probe at t=32s.
        assert_eq!(
            policy.step(TierEvent::Fault { generation: 3 }, s(17)),
            TierAction::None
        );
        assert_eq!(
            policy.state(),
            TierState::Live {
                tier: 1,
                generation: 2,
                promote_at: Some(s(32)),
            }
        );

        // At t=32s: second probe succeeds and commits promotion to tier 0.
        assert_eq!(
            policy.step(TierEvent::Tick, s(32)),
            TierAction::Promote {
                tier: 0,
                generation: 4
            }
        );
        assert_eq!(
            policy.step(TierEvent::Live { generation: 4 }, s(33)),
            TierAction::CommitPromotion {
                tier: 0,
                generation: 4
            }
        );
        assert!(!policy.is_degraded());
        assert_eq!(policy.active_tier(), Some(0));
        assert_eq!(policy.next_deadline(), None);
    }

    #[test]
    fn active_lower_tier_fault_during_promotion_keeps_in_flight_tier0_probe() {
        let mut policy = TierPolicy::new(2);
        policy.step(TierEvent::Start, s(0));
        policy.step(TierEvent::Fault { generation: 1 }, s(0));
        policy.step(TierEvent::Live { generation: 2 }, s(1));
        assert_eq!(
            policy.step(TierEvent::Tick, s(15)),
            TierAction::Promote {
                tier: 0,
                generation: 3
            }
        );

        // Tier 1 dies while tier 0 probe (gen 3) is still opening.
        assert_eq!(
            policy.step(TierEvent::Fault { generation: 2 }, s(16)),
            TierAction::DropActiveKeepProbe {
                probe_generation: 3
            }
        );
        assert_eq!(
            policy.state(),
            TierState::Opening {
                tier: 0,
                generation: 3
            }
        );

        // If the probe then faults, it falls back cleanly to tier 1 (gen 4).
        assert_eq!(
            policy.step(TierEvent::Fault { generation: 3 }, s(17)),
            TierAction::Open {
                tier: 1,
                generation: 4
            }
        );
    }

    #[test]
    fn explicit_retry_bypasses_backoff_and_degraded_timer() {
        let mut policy = TierPolicy::new(2);
        assert_eq!(
            policy.step(TierEvent::Start, s(0)),
            TierAction::Open {
                tier: 0,
                generation: 1
            }
        );
        assert_eq!(
            policy.step(TierEvent::Fault { generation: 1 }, s(0)),
            TierAction::Open {
                tier: 1,
                generation: 2
            }
        );
        assert_eq!(
            policy.step(TierEvent::Live { generation: 2 }, s(1)),
            TierAction::None
        );

        // Explicit retry while degraded immediately reopens tier 0.
        assert_eq!(
            policy.retry(s(3)),
            TierAction::Open {
                tier: 0,
                generation: 3
            }
        );
        assert_eq!(policy.active_tier(), Some(0));

        // Fail both tiers into Unavailable.
        assert_eq!(
            policy.step(TierEvent::Fault { generation: 3 }, s(3)),
            TierAction::Open {
                tier: 1,
                generation: 4
            }
        );
        assert_eq!(
            policy.step(TierEvent::Fault { generation: 4 }, s(4)),
            TierAction::Unavailable {
                retry_in: TIER_RETRY_INTERVAL
            }
        );

        // Explicit retry at t=6s (well before t=19s) immediately opens tier 0.
        assert_eq!(
            policy.retry(s(6)),
            TierAction::Open {
                tier: 0,
                generation: 6
            }
        );
        assert!(!policy.is_unavailable());
    }

    #[test]
    fn all_tiers_failed_waits_15s_before_retrying_tier0() {
        let mut policy = TierPolicy::new(1);
        assert_eq!(
            policy.step(TierEvent::Start, s(10)),
            TierAction::Open {
                tier: 0,
                generation: 1
            }
        );
        assert_eq!(
            policy.step(TierEvent::Fault { generation: 1 }, s(12)),
            TierAction::Unavailable {
                retry_in: TIER_RETRY_INTERVAL
            }
        );
        assert_eq!(policy.step(TierEvent::Tick, s(12)), TierAction::None);
        assert_eq!(policy.step(TierEvent::Tick, ms(26_999)), TierAction::None);
        assert_eq!(
            policy.step(TierEvent::Tick, s(27)),
            TierAction::Open {
                tier: 0,
                generation: 3
            }
        );
    }

    #[test]
    fn stale_generation_events_are_ignored_in_every_state() {
        let mut policy = TierPolicy::new(2);

        // Idle ignores any generation.
        assert_eq!(
            policy.step(TierEvent::Fault { generation: 1 }, s(0)),
            TierAction::None
        );
        assert_eq!(
            policy.step(TierEvent::Live { generation: 1 }, s(0)),
            TierAction::None
        );

        // Opening tier 0 (gen 1) ignores gen 0 / gen 2 / gen 99.
        assert_eq!(
            policy.step(TierEvent::Start, s(0)),
            TierAction::Open {
                tier: 0,
                generation: 1
            }
        );
        for stale in [0, 2, 99] {
            assert_eq!(
                policy.step(TierEvent::Fault { generation: stale }, s(1)),
                TierAction::None
            );
            assert_eq!(
                policy.step(TierEvent::Live { generation: stale }, s(1)),
                TierAction::None
            );
        }
        assert_eq!(
            policy.state(),
            TierState::Opening {
                tier: 0,
                generation: 1
            }
        );

        // Fault gen 1 -> Opening tier 1 (gen 2); late gen 1 events are ignored.
        assert_eq!(
            policy.step(TierEvent::Fault { generation: 1 }, s(1)),
            TierAction::Open {
                tier: 1,
                generation: 2
            }
        );
        assert_eq!(
            policy.step(TierEvent::Live { generation: 1 }, s(2)),
            TierAction::None
        );
        assert_eq!(
            policy.step(TierEvent::Fault { generation: 1 }, s(2)),
            TierAction::None
        );
        assert_eq!(
            policy.step(TierEvent::Live { generation: 2 }, s(2)),
            TierAction::None
        );

        // Promoting (active gen 2, probe gen 3) ignores gen 1 and gen 99.
        assert_eq!(
            policy.step(TierEvent::PromoteNow, s(3)),
            TierAction::Promote {
                tier: 0,
                generation: 3
            }
        );
        assert_eq!(
            policy.step(TierEvent::Fault { generation: 1 }, s(4)),
            TierAction::None
        );
        assert_eq!(
            policy.step(TierEvent::Live { generation: 1 }, s(4)),
            TierAction::None
        );
        assert_eq!(
            policy.step(TierEvent::Fault { generation: 99 }, s(4)),
            TierAction::None
        );

        // Stop invalidates both active gen 2 and probe gen 3.
        assert_eq!(policy.step(TierEvent::Stop, s(5)), TierAction::None);
        assert_eq!(policy.state(), TierState::Idle);
        for old in [1, 2, 3] {
            assert_eq!(
                policy.step(TierEvent::Fault { generation: old }, s(6)),
                TierAction::None
            );
            assert_eq!(
                policy.step(TierEvent::Live { generation: old }, s(6)),
                TierAction::None
            );
        }
        assert_eq!(policy.state(), TierState::Idle);
    }

    #[test]
    fn zero_tier_route_stays_idle_safely() {
        let mut policy = TierPolicy::new(0);
        for ev in [
            TierEvent::Start,
            TierEvent::Tick,
            TierEvent::Retry,
            TierEvent::PromoteNow,
            TierEvent::Live { generation: 1 },
            TierEvent::Fault { generation: 1 },
            TierEvent::Stop,
        ] {
            assert_eq!(policy.step(ev, s(15)), TierAction::None);
            assert_eq!(policy.state(), TierState::Idle);
            assert_eq!(policy.active_tier(), None);
            assert!(!policy.is_unavailable());
        }
    }
}
