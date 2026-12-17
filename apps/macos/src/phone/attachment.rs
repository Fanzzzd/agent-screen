//! The first frame and any later liveness probe use the same route.

use super::{PhoneShot, runtime, wda};
use agent_screen_model::phone::{PhoneInfo, PhoneRoute};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

pub(crate) enum FirstShotError {
    Screenshot(String),
    Unavailable(String),
}

#[derive(Clone, Copy)]
enum Route {
    Wda(wda::WdaRoute),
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
            Self::Wda(route) => runtime::rt()
                .block_on(wda::probe_route(serial, route, Duration::from_secs(2)))
                .map_err(|error| {
                    wda::invalidate_probe(serial);
                    format!("WebDriverAgent lost the connection during attachment: {error}")
                }),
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
) -> (RouteCheck, Result<PhoneShot, FirstShotError>) {
    let (route, shot) = if let Some(target) = wda::WdaTarget::from_info(info) {
        let route = wda::resolve_wda_route(&target);
        (
            Route::Wda(route),
            wda::capture_on_route(target.serial(), route),
        )
    } else {
        let route = if info.route == PhoneRoute::IosCoreDevice {
            Route::CoreDevice
        } else {
            Route::Other
        };
        (route, super::capture(info))
    };
    let (check, status) = route.check(&info.serial);
    (
        check,
        status.and_then(|()| shot.map_err(FirstShotError::Screenshot)),
    )
}
