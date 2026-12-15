//! Pure cursor-guard rules (no OS calls).
//!
//! Keeps the user's real pointer off Hidden Displays owned by Agent Screen
//! (active Agent Displays, Spares, retiring displays, fillers, and other
//! instances' virtual displays), while leaving physical User Displays,
//! Universal Control peer Macs, and `AeroSpace`'s closet untouched — and never
//! remembering a Hidden Display or `AeroSpace`'s closet as a safe return point.

use crate::model::{DisplayId, Rect};
#[cfg(not(test))]
use crate::prelude::*;

/// How the cursor guard treats an active display.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GuardRole {
    /// Physical screen the user sees. Valid for `last_good` and pull-back targets.
    User,
    /// Agent Screen virtual display (live, Spare, retiring, filler, or another
    /// instance's). The pointer must not stay here.
    Guarded,
    /// Display the guard neither blocks nor treats as a user screen (`AeroSpace`'s
    /// closet, or a display temporarily allowed for Viewer Passthrough).
    Ignored,
}

/// Classify a display for cursor guarding.
#[expect(
    clippy::fn_params_excessive_bools,
    reason = "independent facts the shell reports, each named at the call site"
)]
pub fn classify_display(
    is_agent_screen: bool,
    is_closet: bool,
    owned_virtual: bool,
    allowed: bool,
) -> GuardRole {
    if is_closet || allowed {
        GuardRole::Ignored
    } else if owned_virtual {
        GuardRole::Guarded
    } else if is_agent_screen {
        // Another instance's Agent Display: don't fight its Input Loans, and
        // never treat it as a physical User Display or return target.
        GuardRole::Ignored
    } else {
        GuardRole::User
    }
}

/// Snapshot of one active display for cursor guarding.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct GuardDisplay {
    pub id: DisplayId,
    pub bounds: Rect,
    pub role: GuardRole,
}

/// Compiled display geometry for fast, allocation-free checks inside an event
/// tap callback and the fallback poller.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct GuardLayout {
    pub guarded: Vec<Rect>,
    pub users: Vec<Rect>,
    pub fallback: Option<(f64, f64)>,
}

/// What the cursor guard should do for one observed cursor location.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Decision {
    /// Cursor is on a physical User Display: remember `last_good`.
    Keep { last_good: (f64, f64) },
    /// Cursor is off guarded displays and off User Displays (e.g. Universal
    /// Control or `AeroSpace`'s closet), or no User Display is awake: do nothing
    /// and preserve the prior `last_good`.
    Ignore,
    /// Cursor is on a guarded Hidden Display: move it back to `to`.
    PullBack { to: (f64, f64) },
}

fn has_area(rect: &Rect) -> bool {
    rect.width > 0.0 && rect.height > 0.0
}

impl GuardLayout {
    pub fn from_displays(displays: &[GuardDisplay], main_display: Option<DisplayId>) -> Self {
        let mut guarded = Vec::new();
        let mut users = Vec::new();
        let mut main_user_mid = None;

        for display in displays {
            if !has_area(&display.bounds) {
                continue;
            }
            match display.role {
                GuardRole::User => {
                    if main_display == Some(display.id) {
                        main_user_mid = Some(display.bounds.mid());
                    }
                    users.push(display.bounds);
                }
                GuardRole::Guarded => guarded.push(display.bounds),
                GuardRole::Ignored => {}
            }
        }

        let fallback = main_user_mid.or_else(|| users.first().map(Rect::mid));
        Self {
            guarded,
            users,
            fallback,
        }
    }

    /// Whether at least one guarded display is present.
    pub fn is_active(&self) -> bool {
        !self.guarded.is_empty()
    }

    pub fn is_on_user(&self, point: (f64, f64)) -> bool {
        self.users.iter().any(|area| area.contains(point))
    }

    pub fn is_guarded(&self, point: (f64, f64)) -> bool {
        self.guarded.iter().any(|area| area.contains(point))
    }

    /// Choose a safe point on a physical User Display to return the cursor to.
    /// Rejects stale `last_good` points that no longer lie on any User Display.
    pub fn escape_point(&self, last_good: Option<(f64, f64)>) -> Option<(f64, f64)> {
        if let Some(point) = last_good
            && self.is_on_user(point)
        {
            return Some(point);
        }
        self.fallback
    }

    /// Decide whether to keep, ignore, or pull back a cursor at `at`.
    pub fn decide(&self, at: (f64, f64), last_good: Option<(f64, f64)>) -> Decision {
        // A visible physical screen always wins over a transient overlap.
        if self.is_on_user(at) {
            return Decision::Keep { last_good: at };
        }
        if self.is_guarded(at) {
            return match self.escape_point(last_good) {
                Some(to) => Decision::PullBack { to },
                None => Decision::Ignore,
            };
        }
        Decision::Ignore
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn laptop() -> GuardDisplay {
        GuardDisplay {
            id: 1,
            bounds: Rect::new(0.0, 0.0, 1728.0, 1117.0),
            role: GuardRole::User,
        }
    }

    fn spare(id: DisplayId, x: f64, y: f64) -> GuardDisplay {
        GuardDisplay {
            id,
            bounds: Rect::new(x, y, 1280.0, 800.0),
            role: classify_display(true, false, true, false),
        }
    }

    fn closet() -> GuardDisplay {
        GuardDisplay {
            id: 1759,
            bounds: Rect::new(-1728.0, 1117.0, 1728.0, 1117.0),
            role: classify_display(false, true, false, false),
        }
    }

    #[test]
    fn guards_spares_and_ignores_other_instance_virtual_displays() {
        let other_instance = GuardDisplay {
            id: 2302,
            bounds: Rect::new(-1280.0, -800.0, 1280.0, 800.0),
            role: classify_display(true, false, false, false),
        };
        let layout = GuardLayout::from_displays(
            &[
                laptop(),
                spare(2301, -1280.0, 0.0),
                other_instance,
                closet(),
            ],
            Some(1),
        );
        assert!(layout.is_active());
        // Owned Spare is guarded even with no active Agent Session.
        assert_eq!(
            layout.decide((-640.0, 400.0), Some((200.0, 300.0))),
            Decision::PullBack { to: (200.0, 300.0) }
        );
        // Another instance's virtual display is ignored (doesn't fight its Input Loans
        // and never pollutes last_good).
        assert_eq!(
            layout.decide((-640.0, -400.0), Some((200.0, 300.0))),
            Decision::Ignore
        );
        // Stale last_good pointing inside another instance's display is rejected.
        assert_eq!(
            layout.decide((-640.0, 400.0), Some((-640.0, -400.0))),
            Decision::PullBack { to: (864.0, 558.5) }
        );
    }

    #[test]
    fn closet_and_universal_control_do_not_pollute_last_good_or_trigger_pullback() {
        let layout = GuardLayout::from_displays(
            &[laptop(), spare(2301, -1280.0, -800.0), closet()],
            Some(1),
        );
        // Inside AeroSpace closet: ignored, not pulled by Agent Screen, not saved as last_good.
        assert_eq!(
            layout.decide((-1000.0, 1500.0), Some((400.0, 500.0))),
            Decision::Ignore
        );
        // Outside all local displays (Universal Control peer Mac on the right): ignored.
        assert_eq!(
            layout.decide((2500.0, 400.0), Some((400.0, 500.0))),
            Decision::Ignore
        );
        // Even if a stale coordinate from AeroSpace's closet were passed as last_good,
        // pulling out of a guarded display rejects it and falls back to the main user display.
        assert_eq!(
            layout.decide((-640.0, -400.0), Some((-1000.0, 1500.0))),
            Decision::PullBack { to: (864.0, 558.5) }
        );
    }

    #[test]
    fn stale_last_good_from_unplugged_external_display_is_rejected() {
        let layout = GuardLayout::from_displays(&[laptop(), spare(2301, 1728.0, -800.0)], Some(1));
        // Previously on an external display at x=2500 that was unplugged.
        assert_eq!(
            layout.decide((2000.0, -400.0), Some((2500.0, 400.0))),
            Decision::PullBack { to: (864.0, 558.5) }
        );
    }

    #[test]
    fn falls_back_to_first_user_display_if_main_is_hidden_or_missing() {
        let external = GuardDisplay {
            id: 2,
            bounds: Rect::new(1728.0, 0.0, 2560.0, 1440.0),
            role: GuardRole::User,
        };
        let layout = GuardLayout::from_displays(&[spare(2301, 0.0, 0.0), external], Some(2301));
        assert_eq!(
            layout.decide((500.0, 400.0), None),
            Decision::PullBack {
                to: (3008.0, 720.0)
            }
        );
    }

    #[test]
    fn does_not_pull_back_when_no_user_displays_are_awake() {
        let layout = GuardLayout::from_displays(&[spare(2301, -1280.0, -800.0)], Some(1));
        assert!(layout.is_active());
        assert_eq!(
            layout.decide((-640.0, -400.0), Some((200.0, 200.0))),
            Decision::Ignore
        );
    }

    #[test]
    fn allowed_display_is_not_guarded_and_preserves_user_last_good() {
        let passthrough = GuardDisplay {
            id: 2301,
            bounds: Rect::new(-1280.0, -800.0, 1280.0, 800.0),
            role: classify_display(true, false, true, true),
        };
        let layout = GuardLayout::from_displays(&[laptop(), passthrough], Some(1));
        assert!(!layout.is_active());
        assert_eq!(
            layout.decide((-640.0, -400.0), Some((200.0, 200.0))),
            Decision::Ignore
        );
    }

    #[test]
    fn visible_user_screen_wins_over_transient_overlap() {
        let overlapping = spare(2301, 0.0, 0.0);
        let layout = GuardLayout::from_displays(&[laptop(), overlapping], Some(1));
        assert_eq!(
            layout.decide((500.0, 400.0), Some((100.0, 100.0))),
            Decision::Keep {
                last_good: (500.0, 400.0)
            }
        );
    }
}
