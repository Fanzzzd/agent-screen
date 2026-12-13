//! Launch an already-installed `WebDriverAgentRunner` in pure Rust over
//! `idevice` (`InstallationProxyClient` + `XCUITestService`): the iOS 17+
//! userspace RSD tunnel or iOS 11-16 lockdown, with no `xcodebuild` and no
//! sudo.

use crate::phone::ios_usb::{CONNECT_TIMEOUT, lockdown_pairing_note, usb_provider_for};
use crate::phone::runtime::rt;
use crate::phone::wda::PROBE_TIMEOUT;
use crate::phone::wda::http::raw_wda_json;
use agent_screen_model::remote_phone::DEFAULT_WDA_PORT;
use agent_screen_model::wda::select_installed_wda_bundle;
use idevice::provider::{IdeviceProvider, UsbmuxdProvider};
use idevice::services::dvt::xctest::listener::XCUITestListener;
use idevice::services::dvt::xctest::{TestConfig, WdaRunHandle, XCUITestService};
use idevice::services::installation_proxy::InstallationProxyClient;
use idevice::{IdeviceError, IdeviceService};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Outcome of trying to start an already-installed WDA runner over `idevice`.
pub(crate) enum IdeviceWdaStart {
    Started(WdaRunHandle),
    NotInstalled,
    Failed(String),
}

/// Outcome of starting an already-installed WDA runner whose Tokio task can be
/// both awaited and explicitly aborted by the runner.
pub(super) enum ManagedIdeviceWdaStart {
    Started(tokio::task::JoinHandle<Result<(), IdeviceError>>),
    NotInstalled,
    Failed(String),
}

enum PreparedWda {
    Ready {
        provider: Arc<UsbmuxdProvider>,
        cfg: Box<TestConfig>,
    },
    NotInstalled,
    Failed(String),
}

struct WdaBootstrapListener;

impl XCUITestListener for WdaBootstrapListener {
    fn initialization_for_ui_testing_did_fail(
        &mut self,
        description: &str,
    ) -> impl std::future::Future<Output = Result<(), IdeviceError>> {
        std::future::ready(Err(IdeviceError::UnexpectedResponse(format!(
            "UI testing initialization failed: {description}"
        ))))
    }
}

async fn prepare_installed_wda(udid: &str) -> PreparedWda {
    let provider = match usb_provider_for(udid, CONNECT_TIMEOUT).await {
        Ok(p) => p,
        Err(e) => return PreparedWda::Failed(e),
    };
    let mut install_proxy = match InstallationProxyClient::connect(&*provider).await {
        Ok(c) => c,
        Err(e) => {
            let detail = match lockdown_pairing_note(&e) {
                Some(note) => format!("installation_proxy failed ({note}): {e}"),
                None => format!("installation_proxy failed: {e}"),
            };
            return PreparedWda::Failed(detail);
        }
    };
    let apps = match install_proxy.get_apps(Some("User"), None).await {
        Ok(a) => a,
        Err(e) => {
            return PreparedWda::Failed(format!("failed to list installed iOS apps: {e}"));
        }
    };
    let pairs: Vec<(String, String)> = apps
        .iter()
        .filter_map(|(bundle_id, val)| {
            let exec = val
                .as_dictionary()?
                .get("CFBundleExecutable")?
                .as_string()?
                .to_string();
            Some((bundle_id.clone(), exec))
        })
        .collect();
    let refs: Vec<(&str, &str)> = pairs
        .iter()
        .map(|(b, e)| (b.as_str(), e.as_str()))
        .collect();
    let Some(runner_bundle_id) = select_installed_wda_bundle(&refs).map(ToOwned::to_owned) else {
        return PreparedWda::NotInstalled;
    };
    log::info!(
        "wda {udid}: found installed runner {runner_bundle_id}; launching via idevice XCTest"
    );
    let cfg = match TestConfig::from_installation_proxy(&mut install_proxy, &runner_bundle_id, None)
        .await
    {
        Ok(c) => c,
        Err(e) => {
            return PreparedWda::Failed(format!(
                "failed to build XCTest config for {runner_bundle_id}: {e}"
            ));
        }
    };
    drop(install_proxy);
    PreparedWda::Ready {
        provider,
        cfg: Box::new(cfg),
    }
}

/// Discover an already-installed `WebDriverAgentRunner` on USB iPhone `udid`
/// via `InstallationProxyClient` and launch it directly in pure Rust via
/// `XCUITestService::run_until_wda_ready` (zero `xcodebuild`, zero sudo).
/// Safe to `.await` inside `rt()` (used by `share-ios --start-wda`).
pub(crate) async fn start_installed_wda_async(
    udid: &str,
    readiness_timeout: Duration,
) -> IdeviceWdaStart {
    let (provider, cfg) = match prepare_installed_wda(udid).await {
        PreparedWda::Ready { provider, cfg } => (provider, *cfg),
        PreparedWda::NotInstalled => return IdeviceWdaStart::NotInstalled,
        PreparedWda::Failed(e) => return IdeviceWdaStart::Failed(e),
    };
    let service = XCUITestService::new(provider);
    match service.run_until_wda_ready(cfg, readiness_timeout).await {
        Ok(handle) => IdeviceWdaStart::Started(handle),
        Err(e) => IdeviceWdaStart::Failed(format!("idevice XCTest launch failed: {e}")),
    }
}

/// Start an already-installed `WebDriverAgentRunner` on USB iPhone `udid` and
/// return the spawned runner `JoinHandle` so the runner can both await unexpected
/// exit and abort it cleanly on `stop_for_device` / `shutdown_all`.
pub(super) fn start_installed_wda_managed(
    udid: &str,
    readiness_timeout: Duration,
) -> ManagedIdeviceWdaStart {
    let udid_owned = udid.to_string();
    rt().block_on(async move {
        let (provider, cfg) = match prepare_installed_wda(&udid_owned).await {
            PreparedWda::Ready { provider, cfg } => (provider, *cfg),
            PreparedWda::NotInstalled => return ManagedIdeviceWdaStart::NotInstalled,
            PreparedWda::Failed(e) => return ManagedIdeviceWdaStart::Failed(e),
        };
        let runner_provider: Arc<dyn IdeviceProvider> = provider.clone();
        let task = tokio::spawn(async move {
            let service = XCUITestService::new(runner_provider);
            let mut listener = WdaBootstrapListener;
            Box::pin(service.run(cfg, &mut listener, None)).await
        });
        let deadline = Instant::now() + readiness_timeout;
        loop {
            if task.is_finished() {
                let result = match task.await {
                    Ok(res) => res,
                    Err(e) => {
                        return ManagedIdeviceWdaStart::Failed(format!(
                            "idevice XCTest task join failed: {e}"
                        ));
                    }
                };
                return match result {
                    Ok(()) => ManagedIdeviceWdaStart::Failed(
                        "idevice XCTest runner exited before WebDriverAgent answered".into(),
                    ),
                    Err(e) => {
                        ManagedIdeviceWdaStart::Failed(format!("idevice XCTest launch failed: {e}"))
                    }
                };
            }
            let Err(last_err) = raw_wda_json(
                &*provider,
                DEFAULT_WDA_PORT,
                "GET",
                "/status",
                None,
                PROBE_TIMEOUT,
            )
            .await else {
                return ManagedIdeviceWdaStart::Started(task);
            };
            if Instant::now() >= deadline {
                task.abort();
                return ManagedIdeviceWdaStart::Failed(format!(
                    "idevice XCTest timed out waiting {}s for WebDriverAgent (last /status error: {last_err})",
                    readiness_timeout.as_secs()
                ));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    })
}
