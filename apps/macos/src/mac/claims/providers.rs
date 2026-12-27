//! Window managers that receive Agent Screen's display and window claims.
//! Each provider owns its transport and optional acknowledgement rule.

use agent_screen_model::claims::Claims;
use std::any::Any;
use std::time::Instant;

type DisplayConfirmation = Box<dyn FnOnce(u32) -> Result<(), String> + Send>;
type WindowOwnerGuard = Box<dyn Any + Send>;

/// Why reserving a launching process's future windows with a claim provider failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum OwnerReservationError {
    /// The provider explicitly refused/skipped the reservation in an applied acknowledgement.
    Refused(String),
    /// Transient failure: provider stopped running, capability disappeared, I/O error,
    /// or acknowledgement timed out.
    Unavailable(String),
}

impl std::fmt::Display for OwnerReservationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused(message) | Self::Unavailable(message) => f.write_str(message),
        }
    }
}

pub(crate) trait ClaimProvider: Send + Sync {
    /// Send the current ownership to the window manager.
    fn publish(&self, claims: &Claims) -> Result<(), String>;

    /// Whether a newly claimed window needs this provider's acknowledgement
    /// before Agent Screen can move it.
    fn requires_confirmation(&self) -> bool {
        false
    }

    /// Wait for a newly claimed window to be accepted. A provider that does
    /// not require confirmation is not called.
    fn confirm_window(&self, _window: u32) -> Result<(), String> {
        Ok(())
    }

    /// Reserve a display before Agent Screen creates it. Few providers need
    /// this. None means creation may proceed without a provider reservation.
    fn reserve_display(&self, _name: &str, _serial: u32) -> Result<Option<DisplayClaim>, String> {
        Ok(None)
    }

    /// Reserve admission of a process's future windows. The guard lives for
    /// the launch and releases the reservation when dropped.
    fn reserve_window_owner(
        &self,
        _owner_pid: i32,
    ) -> Result<Option<WindowOwnerGuard>, OwnerReservationError> {
        Ok(None)
    }

    /// Remove the claim files after a panic, and forget what they said, so
    /// the next `publish` writes them again.
    fn withdraw_all(&self) {}

    /// Claim the same again as process `holder`, which stays while the app
    /// restarts: window managers drop the claims of a process that is gone.
    /// Names what `take_back` then removes.
    fn hand_over(&self, _claims: &Claims, _holder: u32) -> Vec<String> {
        Vec::new()
    }

    /// Remove what the last run handed over, once this one published its own.
    fn take_back(&self, _handed: &[String]) {}

    /// Remove the claim files as the app quits, for good: a write under way
    /// must not put one back (`Gate`). Never waits on a lock past `deadline`.
    fn close(&self, _deadline: Instant) {}
}

pub(crate) struct DisplayClaim {
    serial_number: u32,
    confirm: Option<DisplayConfirmation>,
}

impl DisplayClaim {
    pub(crate) fn new(
        serial_number: u32,
        confirm: impl FnOnce(u32) -> Result<(), String> + Send + 'static,
    ) -> Self {
        Self {
            serial_number,
            confirm: Some(Box::new(confirm)),
        }
    }
}

pub(crate) struct DisplayClaims {
    claims: Vec<DisplayClaim>,
}

impl DisplayClaims {
    pub(crate) fn serial_matches(&self, serial: u32) -> bool {
        self.claims
            .iter()
            .all(|claim| claim.serial_number == serial)
    }

    pub(crate) fn confirm(&mut self, display: u32) -> Result<(), String> {
        for claim in &mut self.claims {
            if let Some(confirm) = claim.confirm.take() {
                confirm(display)?;
            }
        }
        Ok(())
    }
}

pub(crate) struct WindowOwnerClaims {
    guards: Vec<WindowOwnerGuard>,
}

impl WindowOwnerClaims {
    pub(crate) fn is_empty(&self) -> bool {
        self.guards.is_empty()
    }
}

static PROVIDERS: [&dyn ClaimProvider; 2] = [
    &crate::mac::aerospace::claims::PROVIDER,
    &crate::mac::omniwm::PROVIDER,
];

/// What each provider handed over, in the order of `PROVIDERS`.
pub(super) fn hand_over(claims: &Claims, holder: u32) -> Vec<Vec<String>> {
    PROVIDERS
        .iter()
        .map(|p| p.hand_over(claims, holder))
        .collect()
}

pub(super) fn take_back(handed: &[Vec<String>]) {
    for (provider, handed) in PROVIDERS.iter().zip(handed) {
        provider.take_back(handed);
    }
}

pub(super) fn publish(claims: &Claims) -> Result<(), String> {
    let mut first_error = None;
    for provider in PROVIDERS {
        if let Err(error) = provider.publish(claims)
            && first_error.is_none()
        {
            first_error = Some(error);
        }
    }
    first_error.map_or(Ok(()), Err)
}

pub(super) fn requires_confirmation() -> bool {
    PROVIDERS
        .iter()
        .any(|provider| provider.requires_confirmation())
}

pub(super) fn confirm_window(window: u32) -> Result<(), String> {
    confirm_window_with(&PROVIDERS, window)
}

fn confirm_window_with(providers: &[&dyn ClaimProvider], window: u32) -> Result<(), String> {
    for provider in providers {
        if provider.requires_confirmation() {
            provider.confirm_window(window)?;
        }
    }
    Ok(())
}

pub(super) fn reserve_display(name: &str, serial: u32) -> Result<DisplayClaims, String> {
    let mut claims = Vec::new();
    for provider in PROVIDERS {
        if let Some(claim) = provider.reserve_display(name, serial)? {
            claims.push(claim);
        }
    }
    Ok(DisplayClaims { claims })
}

pub(super) fn reserve_window_owner(
    owner_pid: i32,
) -> Result<WindowOwnerClaims, OwnerReservationError> {
    let mut guards = Vec::new();
    for provider in PROVIDERS {
        if let Some(guard) = provider.reserve_window_owner(owner_pid)? {
            guards.push(guard);
        }
    }
    Ok(WindowOwnerClaims { guards })
}

pub(super) fn withdraw_all() {
    for provider in PROVIDERS {
        provider.withdraw_all();
    }
}

pub(super) fn close(deadline: Instant) {
    for provider in PROVIDERS {
        provider.close(deadline);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestProvider {
        active: bool,
        refuses_window: bool,
    }

    impl ClaimProvider for TestProvider {
        fn publish(&self, _claims: &Claims) -> Result<(), String> {
            Ok(())
        }

        fn requires_confirmation(&self) -> bool {
            self.active
        }

        fn confirm_window(&self, window: u32) -> Result<(), String> {
            if self.refuses_window {
                Err(format!("window {window} refused"))
            } else {
                Ok(())
            }
        }
    }

    #[test]
    fn an_inactive_provider_never_blocks_a_window() {
        let unavailable = TestProvider {
            active: false,
            refuses_window: true,
        };
        assert_eq!(confirm_window_with(&[&unavailable], 7), Ok(()));
    }

    #[test]
    fn an_active_provider_can_refuse_a_window() {
        let refusing = TestProvider {
            active: true,
            refuses_window: true,
        };
        assert_eq!(
            confirm_window_with(&[&refusing], 7),
            Err("window 7 refused".into())
        );
    }

    #[test]
    fn an_active_provider_can_confirm_a_window() {
        let accepting = TestProvider {
            active: true,
            refuses_window: false,
        };
        assert_eq!(confirm_window_with(&[&accepting], 7), Ok(()));
    }
}
