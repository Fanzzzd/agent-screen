//! The first frame and any later liveness probe use the same route.

use super::PhoneShot;
use agent_screen_model::phone::{PhoneInfo, PhoneRoute};
use std::sync::atomic::{AtomicU64, Ordering};

pub(crate) enum FirstShotError {
    Screenshot(String),
    Unavailable(String),
}

#[derive(Clone, Copy)]
enum Route {
    CoreDevice,
    Other,
}

#[derive(Clone, Copy)]
pub(crate) struct RouteCheck {
    pub(crate) order: u64,
    route: Route,
}

static NEXT: AtomicU64 = AtomicU64::new(1);

impl Route {
    fn check(self, serial: &str) -> (RouteCheck, Result<(), FirstShotError>) {
        let result = match self {
            Self::CoreDevice => match super::ios_cd::not_ready_note(serial) {
                Some(note) => Err(note),
                None => Ok(()),
            },
            Self::Other => Ok(()),
        };

        let check = RouteCheck {
            route: self,
            order: NEXT.fetch_add(1, Ordering::Relaxed),
        };
        (check, result.map_err(FirstShotError::Unavailable))
    }
}

impl RouteCheck {
    pub(crate) fn recheck(self, serial: &str) -> (Self, Result<(), FirstShotError>) {
        self.route.check(serial)
    }
}

pub(crate) fn capture_for_attach(
    info: &PhoneInfo,
    expected_gen: u64,
) -> (RouteCheck, Result<PhoneShot, FirstShotError>) {
    let route = if info.route == PhoneRoute::IosCoreDevice {
        Route::CoreDevice
    } else {
        Route::Other
    };
    let shot = super::capture_at_generation(info, expected_gen);
    let (check, status) = route.check(&info.serial);
    (
        check,
        status.and_then(|()| shot.map_err(FirstShotError::Screenshot)),
    )
}
