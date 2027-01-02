//! `OmniWM`'s transport for the shared claim set. Its capability is optional:
//! without it `OmniWM` is not active and never gates an Agent Screen action.

use agent_screen_model::claims::Claims;
use std::any::Any;
use std::time::Instant;

use crate::mac::claims::providers::{ClaimProvider, DisplayClaim, OwnerReservationError};

pub(crate) struct OmniWMClaims;
pub(crate) static PROVIDER: OmniWMClaims = OmniWMClaims;

impl ClaimProvider for OmniWMClaims {
    fn publish(&self, claims: &Claims) -> Result<(), String> {
        super::sync_from_claims(claims)
    }

    fn requires_confirmation(&self) -> bool {
        super::available()
    }

    fn confirm_window(&self, window: u32) -> Result<(), String> {
        super::wait_window(window)
    }

    fn reserve_display(&self, name: &str, serial: u32) -> Result<Option<DisplayClaim>, String> {
        if !super::available() {
            return Ok(None);
        }
        let Some(reservation) = super::reserve_display(name, serial)? else {
            return Ok(None);
        };
        let serial_number = reservation.serial_number();
        Ok(Some(DisplayClaim::new(serial_number, move |display| {
            reservation.confirm(display)
        })))
    }

    fn reserve_window_owner(
        &self,
        owner_pid: i32,
    ) -> Result<Option<Box<dyn Any + Send>>, OwnerReservationError> {
        if !super::available() {
            return Ok(None);
        }
        Ok(super::reserve_window_owner(owner_pid)?
            .map(|guard| Box::new(guard) as Box<dyn Any + Send>))
    }

    fn withdraw_all(&self) {
        super::publisher().withdraw();
    }

    fn hand_over(&self, _claims: &Claims, holder: u32) -> Vec<String> {
        super::publisher().hand_over(holder)
    }

    fn take_back(&self, handed: &[String]) {
        for producer in handed {
            super::fs::remove_claim_file(&super::root(), producer);
        }
    }

    fn close(&self, deadline: Instant) {
        super::publisher().close(deadline);
    }
}
