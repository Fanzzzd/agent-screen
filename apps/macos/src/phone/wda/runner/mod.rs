//! WebDriverAgent setup for USB iPhones: start an installed runner directly
//! over `idevice`, or download, build, sign and launch one with Xcode, and
//! report each phone's runner phase to the UI.

mod build;
mod idevice;
mod launch;
mod manager;

pub(crate) use idevice::{IdeviceWdaStart, start_installed_wda_async};
pub(crate) use manager::{
    cached_environment, debug_state, phase, probe_environment, shutdown_all, start_async,
    stop_for_device,
};
