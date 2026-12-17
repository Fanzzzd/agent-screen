//! Phone Access Requests and the access decision under Autonomy Mode
//! (ADR 0025, ADR 0033).

use crate::autonomy::Mode;
use crate::model::Owner;
use crate::phone::PhoneId;
use crate::phone::PhonePlatform;
#[cfg(not(test))]
use crate::prelude::*;

/// An unanswered request from an Agent Session to attach to a connected phone.
#[derive(Clone, Debug, PartialEq)]
pub struct PhoneAccessRequest {
    pub id: u64,
    pub phone_id: PhoneId,
    pub phone_name: String,
    pub platform: PhonePlatform,
    pub is_physical: bool,
    pub owner: Owner,
    /// Set when another Agent Session already owns this phone.
    pub held_by: Option<String>,
    /// True when the user previously declined or revoked this phone.
    pub kept_note: bool,
    pub reason: Option<String>,
}

/// Decision made by the Autonomy Mode & ownership rules when an Agent Session
/// asks to connect to a phone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AccessDecision {
    /// Proceed immediately without showing a confirmation card.
    Allow,
    /// Show the approval card and wait for the user's Allow / Decline answer.
    AskUser {
        kept_note: bool,
        held_by: Option<String>,
    },
}

/// Pure policy function for phone attachment under Autonomy Mode (ADR 0025 + ADR 0017).
///
/// - Another Agent Session's phone is never taken automatically in any mode.
/// - The user's explicit instruction in chat, relayed by the agent as
///   `user_instruction` (checked with `access::user_instruction`), replaces the
///   confirmation click in every mode, as it does for windows and Takeovers:
///   it allows an unclaimed phone, a Kept one too.
/// - Without one, a Kept phone (one the user declined or took back) asks.
/// - In Ask mode, without an instruction, the Phone Access Request card asks.
/// - In Auto mode, simulators/emulators auto-allow; physical phones auto-allow only
///   when the user's hands are At Rest.
/// - In YOLO mode, unclaimed non-kept phones allow immediately.
#[expect(
    clippy::fn_params_excessive_bools,
    reason = "each flag is one independent input of the access rule"
)]
pub fn decide_access(
    mode: Mode,
    kept: bool,
    held_by_other: Option<String>,
    has_user_instruction: bool,
    is_physical: bool,
    hands_at_rest: bool,
) -> AccessDecision {
    if held_by_other.is_some() {
        return AccessDecision::AskUser {
            kept_note: false,
            held_by: held_by_other,
        };
    }
    if has_user_instruction {
        return AccessDecision::Allow;
    }
    if kept {
        return AccessDecision::AskUser {
            kept_note: true,
            held_by: None,
        };
    }
    match mode {
        Mode::Ask => AccessDecision::AskUser {
            kept_note: false,
            held_by: None,
        },
        Mode::Auto => {
            if !is_physical || hands_at_rest {
                AccessDecision::Allow
            } else {
                AccessDecision::AskUser {
                    kept_note: false,
                    held_by: None,
                }
            }
        }
        Mode::Yolo => AccessDecision::Allow,
    }
}

/// What the Help Card shows for a phone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PhoneCard {
    /// A Phone Access Request, by its id.
    Access(u64),
    /// A Control Request during a phone's Takeover.
    Control(PhoneId),
    /// A phone's open Help Request.
    Help(PhoneId),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn access_policy_respects_autonomy_kept_and_other_sessions() {
        // Ask mode always asks without explicit user instruction.
        assert_eq!(
            decide_access(Mode::Ask, false, None, false, true, true),
            AccessDecision::AskUser {
                kept_note: false,
                held_by: None
            }
        );
        // Explicit user instruction allows unclaimed phone even in Ask mode.
        assert_eq!(
            decide_access(Mode::Ask, false, None, true, true, false),
            AccessDecision::Allow
        );
        // Another session's phone ALWAYS asks, even in YOLO with user_instruction.
        assert_eq!(
            decide_access(Mode::Yolo, false, Some("Codex".into()), true, false, true),
            AccessDecision::AskUser {
                kept_note: false,
                held_by: Some("Codex".into())
            }
        );
        // Kept phone is never auto-claimed in Auto or YOLO without explicit instruction.
        assert_eq!(
            decide_access(Mode::Yolo, true, None, false, false, true),
            AccessDecision::AskUser {
                kept_note: true,
                held_by: None
            }
        );
        // Auto mode allows emulators immediately, physical phones only at rest.
        assert_eq!(
            decide_access(Mode::Auto, false, None, false, false, false),
            AccessDecision::Allow
        );
        assert_eq!(
            decide_access(Mode::Auto, false, None, false, true, false),
            AccessDecision::AskUser {
                kept_note: false,
                held_by: None
            }
        );
        assert_eq!(
            decide_access(Mode::Auto, false, None, false, true, true),
            AccessDecision::Allow
        );
        // YOLO allows physical phones immediately when unclaimed & not kept.
        assert_eq!(
            decide_access(Mode::Yolo, false, None, false, true, false),
            AccessDecision::Allow
        );
    }

    #[test]
    fn user_instruction_replaces_the_click_but_not_another_sessions_phone() {
        for mode in [Mode::Ask, Mode::Auto, Mode::Yolo] {
            // A Kept phone, a physical phone while the user's hands are busy.
            assert_eq!(
                decide_access(mode, true, None, true, true, false),
                AccessDecision::Allow,
                "{mode:?}"
            );
            assert_eq!(
                decide_access(mode, false, Some("Codex".into()), true, true, true),
                AccessDecision::AskUser {
                    kept_note: false,
                    held_by: Some("Codex".into())
                },
                "{mode:?}"
            );
        }
        // Ask without words always shows the card, kept or not.
        assert_eq!(
            decide_access(Mode::Ask, true, None, false, false, true),
            AccessDecision::AskUser {
                kept_note: true,
                held_by: None
            }
        );
    }
}
