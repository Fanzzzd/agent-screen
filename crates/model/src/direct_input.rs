//! Pure compilation, authorization, and pre-fire execution verification for
//! direct input on a physical User Display (ADR 0032).
//!
//! Keeping these rules OS-free lets every guard (Protected App AX read/write
//! gating, bounded hashed operation tokens, parameter validation, and
//! post-wait target/focus verification) be tested without macOS.

use crate::model::{DisplayId, Rect};

/// Maximum duration accepted for `hold_key` on a User Display, matching the
/// MCP tool schema (10 seconds).
pub const MAX_HOLD_MS: u64 = 10_000;

/// Whether an `act_on_element` action on a User Display only reads state
/// or mutates UI state and therefore must enter the Input Queue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ElementOpKind {
    ReadOnly,
    Mutating,
}

pub fn classify_element_action(action: &str) -> Option<ElementOpKind> {
    match action {
        "read_text" => Some(ElementOpKind::ReadOnly),
        "press" | "show_menu" | "set_value" | "insert_text" | "focus" | "increment"
        | "decrement" | "scroll_into_view" => Some(ElementOpKind::Mutating),
        _ => None,
    }
}

/// Gate Accessibility reads (`get_window_state`, `act_on_element read_text`)
/// on a User Display so Protected Apps cannot be scraped while `unrestricted`
/// is off.
pub fn authorize_user_display_read(
    target_protected: bool,
    unrestricted: bool,
) -> Result<(), &'static str> {
    if target_protected && !unrestricted {
        Err("cannot inspect a Protected App on a User Display while No restrictions is off")
    } else {
        Ok(())
    }
}

/// Validate `hold_key` duration on a User Display without silently clamping
/// values below the MCP schema limit.
pub fn validate_hold_duration_ms(ms: u64) -> Result<u64, &'static str> {
    if ms == 0 || ms > MAX_HOLD_MS {
        Err("duration must be between 1 ms and 10000 ms")
    } else {
        Ok(ms)
    }
}

/// Reject virtual-display input-method parameters on a User Display rather
/// than silently ignoring them.
pub fn reject_ime_flags(
    via_input_method: bool,
    input_source: Option<&str>,
) -> Result<(), &'static str> {
    if via_input_method || input_source.is_some() {
        Err(
            "via_input_method and input_source are not supported on a User Display; omit them to send direct keyboard input",
        )
    } else {
        Ok(())
    }
}

/// Whether an Accessibility element is a password field: macOS gives
/// native and web password fields the role or subrole `AXSecureTextField`.
pub fn is_secure_field(role: Option<&str>, subrole: Option<&str>) -> bool {
    role == Some("AXSecureTextField") || subrole == Some("AXSecureTextField")
}

/// Gate every `act_on_element` action on a User Display's password field:
/// reading, focusing or filling one is refused while No restrictions is
/// off. The user's Allow on a card does not lift this.
pub fn authorize_element(secure_field: bool, unrestricted: bool) -> Result<(), &'static str> {
    if secure_field && !unrestricted {
        Err(
            "the element is a password field; Agent Screen does not read or fill password fields on the user's screen while No restrictions is off",
        )
    } else {
        Ok(())
    }
}

/// Whether direct input on a User Display needs the user's own Allow on a
/// card, which a grant the Autonomy Mode opened never gives: its target is
/// a Protected App (for a drag, at either end), or a macOS prompt is on
/// screen. No restrictions lifts both.
pub fn needs_user_allow(
    target_protected: bool,
    prompt_on_screen: bool,
    unrestricted: bool,
) -> bool {
    !unrestricted && (target_protected || prompt_on_screen)
}

/// What lifts Agent Screen's own blocks for one direct action on a User
/// Display (ADR 0032).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Lift {
    /// No restrictions is on: lifts Protected Apps, macOS prompts, Secure
    /// Input, password fields and unverified targets.
    pub unrestricted: bool,
    /// The user allowed this very request on its card: lifts Protected
    /// Apps and macOS prompts for it, and nothing else.
    pub user_allowed: bool,
}

impl Lift {
    /// Only the No restrictions setting, with no Allow of the user's.
    pub const fn setting(unrestricted: bool) -> Lift {
        Lift {
            unrestricted,
            user_allowed: false,
        }
    }

    fn targets(self) -> bool {
        self.unrestricted || self.user_allowed
    }
}

/// Bounded, deterministic queue operation token for `type` on a User Display.
/// Never embeds typed plaintext into queue metadata and never exceeds
/// `OPERATION_CHARS` even for very long text.
pub fn type_operation_token(display: DisplayId, text: &str) -> String {
    format!(
        "direct-type:{display}:{}:{:016x}",
        text.len(),
        fnv1a64(text.as_bytes())
    )
}

/// Human-facing queue card description for `type` that does not expose
/// potentially sensitive typed text.
pub fn type_reason(text: &str) -> String {
    let chars = text.chars().count();
    if chars == 1 {
        "Type 1 character on the user's screen".into()
    } else {
        format!("Type {chars} characters on the user's screen")
    }
}

/// Bounded, deterministic queue operation token for a queued AX element
/// mutation on a User Display.
pub fn element_operation_token(
    display: DisplayId,
    window_id: u32,
    action: &str,
    element: u64,
    value: Option<&str>,
) -> String {
    let vhash = value.map_or(0, |v| fnv1a64(v.as_bytes()));
    format!("direct-ax:{display}:{window_id}:{action}:{element}:{vhash:016x}")
}

/// Map a live global CG cursor point to screenshot pixels on `area`, or
/// `None` if the cursor currently sits on another screen.
pub fn map_cursor_to_display(cursor: (f64, f64), area: Rect, scale: f64) -> Option<(f64, f64)> {
    if !area.contains(cursor) {
        return None;
    }
    Some(((cursor.0 - area.x) * scale, (cursor.1 - area.y) * scale))
}

/// Both process IDs that can receive or host pointer input at one point on a
/// User Display: the on-screen window's owning `host` process, and any
/// separate `hosted` remote view / `.appex` process (normalized to `None` when
/// equal to `host`). Keeping both distinct ensures an approved hosted service
/// PID can never authorize a different host process (or vice versa).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EndpointPids {
    pub host: i32,
    pub hosted: Option<i32>,
}

impl EndpointPids {
    pub const fn new(host: i32, hosted: Option<i32>) -> Self {
        let hosted = match hosted {
            Some(p) if p > 0 && p != host => Some(p),
            _ => None,
        };
        Self { host, hosted }
    }

    pub const fn host_only(host: i32) -> Self {
        Self { host, hosted: None }
    }

    pub fn involves(self, mut f: impl FnMut(i32) -> bool) -> bool {
        f(self.host) || self.hosted.is_some_and(f)
    }
}

/// Target invariants captured when a direct User Display action is submitted
/// and re-verified right before the Input Loan fires.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TargetExpectation {
    Pointer {
        point: (f64, f64),
        expect_pids: Option<EndpointPids>,
    },
    Drag {
        from: (f64, f64),
        to: (f64, f64),
        expect_pids: Option<EndpointPids>,
        expect_to_pids: Option<EndpointPids>,
    },
    Keyboard {
        expect_pid: Option<i32>,
    },
    Element {
        expect_pid: i32,
        /// The element is a password field (`is_secure_field`).
        secure_field: bool,
    },
}

/// Live macOS state sampled by the loan adapter right before firing a direct
/// User Display action.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LiveObservation {
    pub area: Rect,
    /// Host + optional hosted process IDs currently under the pointer /
    /// drag-from / element target.
    pub hit_pids: Option<EndpointPids>,
    /// Whether either process in `hit_pids` belongs to a Protected App.
    pub hit_protected: bool,
    /// Whether the target point hits an interactive window owned by Agent Screen.
    pub hit_self_ui: bool,
    /// Whether the target point hit a surface whose receiving app could not be
    /// verified (e.g., Window Server's menu bar strip or an unowned surface).
    pub hit_unverified: bool,
    /// For a drag, the host + optional hosted process IDs currently under `to`.
    pub to_hit_pids: Option<EndpointPids>,
    /// For a drag, whether either process under `to` belongs to a Protected App.
    pub to_hit_protected: bool,
    /// For a drag, whether `to` hits an interactive window owned by Agent Screen.
    pub to_hit_self_ui: bool,
    /// For a drag, whether `to` hit a surface whose receiving app could not be
    /// verified.
    pub to_hit_unverified: bool,
    /// Current frontmost app PID.
    pub front_pid: Option<i32>,
    /// Whether `front_pid` belongs to a Protected App.
    pub front_protected: bool,
    /// Whether the frontmost app is Agent Screen itself.
    pub front_self_ui: bool,
    /// Whether the frontmost app's focused window sits on this User Display.
    pub focused_on_display: bool,
    /// Whether the Mac screen is locked.
    pub screen_locked: bool,
    /// Whether a macOS system alert or security prompt is on screen.
    pub system_prompt: bool,
    /// Whether macOS Secure Event Input is active, or, for a keyboard
    /// step, the focused element is a password field.
    pub secure_input: bool,
}

/// Pure pre-fire verification for a direct User Display loan. Guards against
/// lock state, Agent Screen self-UI interaction, geometry shifts, system
/// prompts, Secure Input, post-wait window/app swaps, Protected App drift,
/// and keyboard input landing on another screen. The user's Allow on the
/// request's card (`Lift::user_allowed`) lifts only the Protected App and
/// macOS prompt blocks; No restrictions lifts those, Secure Input, password
/// fields and unverified targets. Nothing lifts the lock, Agent Screen's
/// own windows, or a changed target.
pub fn verify_execution(
    expected_area: Rect,
    expect: TargetExpectation,
    live: &LiveObservation,
    lift: Lift,
) -> Result<(), &'static str> {
    let unrestricted = lift.unrestricted;
    let targets = lift.targets();
    if live.screen_locked {
        return Err("the Mac's screen is locked");
    }
    if live.area != expected_area {
        return Err("the display geometry changed");
    }
    if live.system_prompt && !targets {
        return Err("a macOS system prompt is on screen");
    }
    if live.secure_input && !unrestricted {
        return Err("Secure Input is active");
    }
    match expect {
        TargetExpectation::Pointer { point, expect_pids } => {
            if !live.area.contains(point) {
                return Err("the point is outside its authorized display");
            }
            if live.hit_self_ui {
                return Err("cannot send direct input to Agent Screen's own window");
            }
            let hit_ok = unrestricted
                || (lift.user_allowed && expect_pids.is_some() && live.hit_pids == expect_pids);
            if live.hit_protected && !hit_ok {
                return Err("the window under the point belongs to a Protected App");
            }
            if live.hit_unverified && !unrestricted {
                return Err(
                    "cannot verify which app owns the target under the point while No restrictions is off",
                );
            }
            if let Some(pids) = expect_pids
                && live.hit_pids != Some(pids)
            {
                return Err("the window under the point changed while waiting");
            }
            Ok(())
        }
        TargetExpectation::Drag {
            from,
            to,
            expect_pids,
            expect_to_pids,
        } => {
            if !live.area.contains(from) || !live.area.contains(to) {
                return Err("the drag is outside its authorized display");
            }
            if live.hit_self_ui || live.to_hit_self_ui {
                return Err("cannot send direct input to Agent Screen's own window");
            }
            let from_ok = unrestricted
                || (lift.user_allowed && expect_pids.is_some() && live.hit_pids == expect_pids);
            let to_ok = unrestricted
                || (lift.user_allowed
                    && expect_to_pids.is_some()
                    && live.to_hit_pids == expect_to_pids);
            if (live.hit_protected && !from_ok) || (live.to_hit_protected && !to_ok) {
                return Err("the window under the drag belongs to a Protected App");
            }
            if (live.hit_unverified || live.to_hit_unverified) && !unrestricted {
                return Err(
                    "cannot verify which app owns the target under the drag while No restrictions is off",
                );
            }
            if let Some(pids) = expect_pids
                && live.hit_pids != Some(pids)
            {
                return Err("the window under the drag changed while waiting");
            }
            if let Some(pids) = expect_to_pids
                && live.to_hit_pids != Some(pids)
            {
                return Err("the window under the drag destination changed while waiting");
            }
            Ok(())
        }
        TargetExpectation::Keyboard { expect_pid } => {
            if live.front_self_ui {
                return Err("cannot send direct keyboard input to Agent Screen's own window");
            }
            if live.front_protected && !targets {
                return Err("the focused app is a Protected App");
            }
            if !live.focused_on_display {
                return Err("the focused window is not on this User Display");
            }
            if let Some(pid) = expect_pid
                && live.front_pid != Some(pid)
            {
                return Err("the focused app changed while waiting");
            }
            Ok(())
        }
        TargetExpectation::Element {
            expect_pid,
            secure_field,
        } => {
            if live.hit_self_ui {
                return Err("cannot send direct input to Agent Screen's own window");
            }
            authorize_element(secure_field, unrestricted)?;
            if live.hit_protected && !targets {
                return Err("the target window belongs to a Protected App");
            }
            if live.hit_pids != Some(EndpointPids::host_only(expect_pid)) {
                return Err("the target window is no longer on this User Display");
            }
            Ok(())
        }
    }
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area() -> Rect {
        Rect::new(0.0, 0.0, 1440.0, 900.0)
    }

    #[test]
    fn type_operation_token_is_bounded_and_hides_plaintext() {
        let secret = "s3cr3t-password-".repeat(200);
        let token = type_operation_token(1, &secret);
        assert!(token.len() < 64, "{token}");
        assert!(!token.contains("s3cr3t"));
        assert_eq!(token, type_operation_token(1, &secret));
        assert_ne!(token, type_operation_token(1, "other"));
        let reason = type_reason(&secret);
        assert!(!reason.contains("s3cr3t"));
        assert!(reason.contains(&secret.chars().count().to_string()));
    }

    #[test]
    fn hold_duration_and_ime_validation_reject_invalid_inputs() {
        assert_eq!(validate_hold_duration_ms(1), Ok(1));
        assert_eq!(validate_hold_duration_ms(10_000), Ok(10_000));
        assert!(validate_hold_duration_ms(0).is_err());
        assert!(validate_hold_duration_ms(10_001).is_err());

        assert_eq!(reject_ime_flags(false, None), Ok(()));
        assert!(reject_ime_flags(true, None).is_err());
        assert!(reject_ime_flags(false, Some("com.apple.keylayout.ABC")).is_err());
    }

    #[test]
    fn element_actions_classify_reads_vs_mutations_and_gate_protected_reads() {
        assert_eq!(
            classify_element_action("read_text"),
            Some(ElementOpKind::ReadOnly)
        );
        for op in [
            "press",
            "show_menu",
            "set_value",
            "insert_text",
            "focus",
            "increment",
            "decrement",
            "scroll_into_view",
        ] {
            assert_eq!(
                classify_element_action(op),
                Some(ElementOpKind::Mutating),
                "{op}"
            );
        }
        assert_eq!(classify_element_action("unknown"), None);

        assert!(authorize_user_display_read(true, false).is_err());
        assert!(authorize_user_display_read(true, true).is_ok());
        assert!(authorize_user_display_read(false, false).is_ok());
    }

    #[test]
    fn verify_execution_catches_pid_swap_protected_drift_self_ui_and_system_guards() {
        let p42 = Some(EndpointPids::host_only(42));
        let base = LiveObservation {
            area: area(),
            hit_pids: p42,
            hit_protected: false,
            hit_self_ui: false,
            hit_unverified: false,
            to_hit_pids: p42,
            to_hit_protected: false,
            to_hit_self_ui: false,
            to_hit_unverified: false,
            front_pid: Some(42),
            front_protected: false,
            front_self_ui: false,
            focused_on_display: true,
            screen_locked: false,
            system_prompt: false,
            secure_input: false,
        };

        // Matching pointer passes; swapped PID fails.
        assert!(
            verify_execution(
                area(),
                TargetExpectation::Pointer {
                    point: (100.0, 200.0),
                    expect_pids: p42,
                },
                &base,
                Lift::setting(false),
            )
            .is_ok()
        );
        let swapped = LiveObservation {
            hit_pids: Some(EndpointPids::host_only(99)),
            ..base
        };
        assert!(
            verify_execution(
                area(),
                TargetExpectation::Pointer {
                    point: (100.0, 200.0),
                    expect_pids: p42,
                },
                &swapped,
                Lift::setting(false),
            )
            .is_err()
        );

        // Protected App blocks unless unrestricted.
        let prot = LiveObservation {
            hit_protected: true,
            ..base
        };
        assert!(
            verify_execution(
                area(),
                TargetExpectation::Pointer {
                    point: (100.0, 200.0),
                    expect_pids: p42,
                },
                &prot,
                Lift::setting(false),
            )
            .is_err()
        );
        assert!(
            verify_execution(
                area(),
                TargetExpectation::Pointer {
                    point: (100.0, 200.0),
                    expect_pids: p42,
                },
                &prot,
                Lift::setting(true),
            )
            .is_ok()
        );

        // Self-UI and locked screen are ALWAYS refused even with unrestricted.
        for unrestricted in [false, true] {
            let self_hit = LiveObservation {
                hit_self_ui: true,
                ..base
            };
            assert!(
                verify_execution(
                    area(),
                    TargetExpectation::Pointer {
                        point: (100.0, 200.0),
                        expect_pids: p42,
                    },
                    &self_hit,
                    Lift::setting(unrestricted),
                )
                .is_err()
            );
            let drag_to_self = LiveObservation {
                to_hit_self_ui: true,
                ..base
            };
            assert!(
                verify_execution(
                    area(),
                    TargetExpectation::Drag {
                        from: (10.0, 10.0),
                        to: (200.0, 200.0),
                        expect_pids: p42,
                        expect_to_pids: p42,
                    },
                    &drag_to_self,
                    Lift::setting(unrestricted),
                )
                .is_err()
            );
            let front_self = LiveObservation {
                front_self_ui: true,
                ..base
            };
            assert!(
                verify_execution(
                    area(),
                    TargetExpectation::Keyboard {
                        expect_pid: Some(42),
                    },
                    &front_self,
                    Lift::setting(unrestricted),
                )
                .is_err()
            );
            let locked = LiveObservation {
                screen_locked: true,
                ..base
            };
            assert!(
                verify_execution(
                    area(),
                    TargetExpectation::Element {
                        expect_pid: 42,
                        secure_field: false,
                    },
                    &locked,
                    Lift::setting(unrestricted),
                )
                .is_err()
            );
        }

        // Drag destination Protected App, system prompt, and Secure Input block when !unrestricted.
        let drag_to_prot = LiveObservation {
            to_hit_protected: true,
            ..base
        };
        assert!(
            verify_execution(
                area(),
                TargetExpectation::Drag {
                    from: (10.0, 10.0),
                    to: (200.0, 200.0),
                    expect_pids: p42,
                    expect_to_pids: p42,
                },
                &drag_to_prot,
                Lift::setting(false),
            )
            .is_err()
        );
        assert!(
            verify_execution(
                area(),
                TargetExpectation::Drag {
                    from: (10.0, 10.0),
                    to: (200.0, 200.0),
                    expect_pids: p42,
                    expect_to_pids: p42,
                },
                &drag_to_prot,
                Lift::setting(true),
            )
            .is_ok()
        );

        let prompt = LiveObservation {
            system_prompt: true,
            ..base
        };
        assert!(
            verify_execution(
                area(),
                TargetExpectation::Element {
                    expect_pid: 42,
                    secure_field: false,
                },
                &prompt,
                Lift::setting(false),
            )
            .is_err()
        );
        assert!(
            verify_execution(
                area(),
                TargetExpectation::Element {
                    expect_pid: 42,
                    secure_field: false,
                },
                &prompt,
                Lift::setting(true),
            )
            .is_ok()
        );

        let secure = LiveObservation {
            secure_input: true,
            ..base
        };
        assert!(
            verify_execution(
                area(),
                TargetExpectation::Element {
                    expect_pid: 42,
                    secure_field: false,
                },
                &secure,
                Lift::setting(false),
            )
            .is_err()
        );
        assert!(
            verify_execution(
                area(),
                TargetExpectation::Element {
                    expect_pid: 42,
                    secure_field: false,
                },
                &secure,
                Lift::setting(true),
            )
            .is_ok()
        );

        // Unverified targets (such as Window Server menu bar chrome) block
        // when !unrestricted and pass when unrestricted.
        let unverified = LiveObservation {
            hit_pids: None,
            hit_unverified: true,
            ..base
        };
        assert!(
            verify_execution(
                area(),
                TargetExpectation::Pointer {
                    point: (100.0, 10.0),
                    expect_pids: None,
                },
                &unverified,
                Lift::setting(false),
            )
            .is_err()
        );
        assert!(
            verify_execution(
                area(),
                TargetExpectation::Pointer {
                    point: (100.0, 10.0),
                    expect_pids: None,
                },
                &unverified,
                Lift::setting(true),
            )
            .is_ok()
        );

        // Keyboard fails when focused window is on another screen or app changed.
        let other_screen = LiveObservation {
            focused_on_display: false,
            ..base
        };
        assert!(
            verify_execution(
                area(),
                TargetExpectation::Keyboard {
                    expect_pid: Some(42),
                },
                &other_screen,
                Lift::setting(false),
            )
            .is_err()
        );
        let other_app = LiveObservation {
            front_pid: Some(77),
            ..base
        };
        assert!(
            verify_execution(
                area(),
                TargetExpectation::Keyboard {
                    expect_pid: Some(42),
                },
                &other_app,
                Lift::setting(false),
            )
            .is_err()
        );
    }

    #[test]
    fn the_users_allow_lifts_protected_apps_and_prompts_only() {
        let p42 = Some(EndpointPids::host_only(42));
        let base = LiveObservation {
            area: area(),
            hit_pids: p42,
            hit_protected: false,
            hit_self_ui: false,
            hit_unverified: false,
            to_hit_pids: p42,
            to_hit_protected: false,
            to_hit_self_ui: false,
            to_hit_unverified: false,
            front_pid: Some(42),
            front_protected: false,
            front_self_ui: false,
            focused_on_display: true,
            screen_locked: false,
            system_prompt: false,
            secure_input: false,
        };
        let allowed = Lift {
            unrestricted: false,
            user_allowed: true,
        };
        let click = TargetExpectation::Pointer {
            point: (100.0, 200.0),
            expect_pids: p42,
        };
        let keys = TargetExpectation::Keyboard {
            expect_pid: Some(42),
        };
        // A prompt on screen, or a Protected App under the point: the
        // mode alone refuses; the user's Allow and No restrictions run it.
        for live in [
            LiveObservation {
                system_prompt: true,
                ..base
            },
            LiveObservation {
                hit_protected: true,
                front_protected: true,
                ..base
            },
        ] {
            assert!(verify_execution(area(), click, &live, Lift::setting(false)).is_err());
            assert!(verify_execution(area(), click, &live, allowed).is_ok());
            assert!(verify_execution(area(), click, &live, Lift::setting(true)).is_ok());
            assert!(verify_execution(area(), keys, &live, allowed).is_ok());
        }
        let drag = TargetExpectation::Drag {
            from: (10.0, 10.0),
            to: (200.0, 200.0),
            expect_pids: p42,
            expect_to_pids: p42,
        };
        let drag_to_protected = LiveObservation {
            to_hit_protected: true,
            ..base
        };
        assert!(verify_execution(area(), drag, &drag_to_protected, Lift::setting(false)).is_err());
        assert!(verify_execution(area(), drag, &drag_to_protected, allowed).is_ok());
        // A replacement Protected App appearing at the drag destination MUST
        // be refused even when the user clicked Allow for the original drag.
        let drag_replacement_protected = LiveObservation {
            to_hit_pids: Some(EndpointPids::host_only(99)),
            to_hit_protected: true,
            ..base
        };
        assert!(verify_execution(area(), drag, &drag_replacement_protected, allowed).is_err());
        // Keeping the same hosted protected PID while swapping the host window
        // to a different process MUST also be refused even with explicit Allow.
        let hosted_orig = Some(EndpointPids::new(42, Some(700)));
        let hosted_new_host = Some(EndpointPids::new(99, Some(700)));
        let hosted_drag = TargetExpectation::Drag {
            from: (10.0, 10.0),
            to: (200.0, 200.0),
            expect_pids: p42,
            expect_to_pids: hosted_orig,
        };
        let same_hosted_swapped_host = LiveObservation {
            to_hit_pids: hosted_new_host,
            to_hit_protected: true,
            ..base
        };
        assert!(verify_execution(area(), hosted_drag, &same_hosted_swapped_host, allowed).is_err());
        let same_hosted_same_host = LiveObservation {
            to_hit_pids: hosted_orig,
            to_hit_protected: true,
            ..base
        };
        assert!(verify_execution(area(), hosted_drag, &same_hosted_same_host, allowed).is_ok());
        let drag_unknown_dest = TargetExpectation::Drag {
            from: (10.0, 10.0),
            to: (200.0, 200.0),
            expect_pids: p42,
            expect_to_pids: None,
        };
        assert!(
            verify_execution(
                area(),
                drag_unknown_dest,
                &drag_replacement_protected,
                allowed
            )
            .is_err()
        );
        // The Allow still checks the target, and lifts neither the lock,
        // Agent Screen's own windows, Secure Input, a password field nor
        // an unverified target.
        let swapped = LiveObservation {
            system_prompt: true,
            hit_pids: Some(EndpointPids::host_only(7)),
            ..base
        };
        assert!(verify_execution(area(), click, &swapped, allowed).is_err());
        for live in [
            LiveObservation {
                screen_locked: true,
                ..base
            },
            LiveObservation {
                hit_self_ui: true,
                ..base
            },
            LiveObservation {
                secure_input: true,
                ..base
            },
            LiveObservation {
                hit_unverified: true,
                ..base
            },
        ] {
            assert!(
                verify_execution(area(), click, &live, allowed).is_err(),
                "{live:?}"
            );
        }
        let password = TargetExpectation::Element {
            expect_pid: 42,
            secure_field: true,
        };
        assert!(verify_execution(area(), password, &base, allowed).is_err());
        assert!(verify_execution(area(), password, &base, Lift::setting(true)).is_ok());
    }

    #[test]
    fn password_fields_and_allow_needs() {
        assert!(is_secure_field(Some("AXSecureTextField"), None));
        assert!(is_secure_field(
            Some("AXTextField"),
            Some("AXSecureTextField")
        ));
        assert!(!is_secure_field(Some("AXTextField"), None));
        assert!(!is_secure_field(None, None));
        assert!(authorize_element(true, false).is_err());
        assert!(authorize_element(true, true).is_ok());
        assert!(authorize_element(false, false).is_ok());
        assert!(needs_user_allow(true, false, false));
        assert!(needs_user_allow(false, true, false));
        assert!(!needs_user_allow(false, false, false));
        assert!(!needs_user_allow(true, true, true));
    }

    #[test]
    fn cursor_maps_inside_display_and_returns_none_outside() {
        assert_eq!(
            map_cursor_to_display((100.0, 200.0), Rect::new(50.0, 100.0, 800.0, 600.0), 2.0),
            Some((100.0, 200.0))
        );
        assert_eq!(
            map_cursor_to_display((10.0, 200.0), Rect::new(50.0, 100.0, 800.0, 600.0), 2.0),
            None
        );
    }
}
