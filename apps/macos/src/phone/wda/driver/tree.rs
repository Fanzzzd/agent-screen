//! The live XCUI element tree via WDA `/source`, read under full-tree
//! snapshot limits that are restored to the fast interactive ones after.

use super::format_wda_capture_err;
use crate::phone::runtime::rt;
use crate::phone::wda::commands::wda_source;
use crate::phone::wda::http::WdaHttpError;
use crate::phone::wda::route::{WdaRoute, resolve_provider, resolve_wda_route};
use crate::phone::wda::session::{
    clear_session, ensure_session_id, force_new_session_id_with_pool, set_wda_snapshot_mode,
    wda_scale,
};
use crate::phone::wda::state::{HttpConnSlot, SnapshotMode, http_conn_slot, with_state};
use crate::phone::wda::{HTTP_TIMEOUT, PROBE_TIMEOUT, UI_TREE_TIMEOUT, WdaTarget};
use agent_screen_model::phone_tree::{PhoneTree, parse_ios_xml};
use idevice::provider::IdeviceProvider;
use std::time::Duration;

/// Dump the live XCUI accessibility hierarchy via WDA `/source`.
///
/// Temporarily raises `snapshotMaxDepth` / `snapshotMaxChildren` to full-tree
/// limits around `GET /session/{sid}/source` and unconditionally restores the
/// fast interactive `1 / 1` limits immediately afterward.
pub(crate) fn ui_tree_target(target: &WdaTarget) -> Result<PhoneTree, String> {
    let serial = target.serial();
    let route = resolve_wda_route(target);
    rt().block_on(async {
        let (provider, ports) = resolve_provider(serial, route, HTTP_TIMEOUT).await?;
        let pool = http_conn_slot(serial, route, ports.http);
        let wda = TreeReader {
            serial,
            route,
            provider: &*provider,
            pool: pool.as_ref(),
            port: ports.http,
        };
        let sid = ensure_session_id(serial, route, wda.provider, wda.pool, wda.port).await?;
        let (sx, _sy) = wda_scale(serial, route, wda.provider, wda.pool, wda.port)
            .await
            .map_err(|e| format!("WDA scale failed: {e}"))?;
        let mut session = TreeSession {
            sid,
            retried_stale: false,
            full_tree: false,
        };
        wda.raise_limits(&mut session).await?;
        let xml = wda.source(&mut session).await;
        wda.restore_limits(&session).await;
        parse_ios_xml(&xml?, sx)
    })
}

/// The session one tree read runs on, and what it has done to it.
struct TreeSession {
    sid: String,
    /// Already recreated once after a stale-session error.
    retried_stale: bool,
    /// Full-tree limits are on and must be restored.
    full_tree: bool,
}

struct TreeReader<'a> {
    serial: &'a str,
    route: WdaRoute,
    provider: &'a dyn IdeviceProvider,
    pool: Option<&'a HttpConnSlot>,
    port: u16,
}

impl TreeReader<'_> {
    async fn set_mode(
        &self,
        sid: &str,
        mode: SnapshotMode,
        timeout: Duration,
    ) -> Result<bool, WdaHttpError> {
        set_wda_snapshot_mode(
            self.serial,
            self.route,
            self.provider,
            self.pool,
            self.port,
            sid,
            mode,
            timeout,
        )
        .await
    }

    async fn fresh_session(&self) -> Result<String, String> {
        clear_session(self.serial, self.route);
        force_new_session_id_with_pool(self.serial, self.route, self.provider, self.pool, self.port)
            .await
    }

    /// Turn on full-tree limits, recreating a stale session once. Fails only
    /// when the phone is locked.
    async fn raise_limits(&self, session: &mut TreeSession) -> Result<(), String> {
        let serial = self.serial;
        match self
            .set_mode(&session.sid, SnapshotMode::FullTree, HTTP_TIMEOUT)
            .await
        {
            Ok(applied) => session.full_tree = applied,
            Err(err) if err.is_code_41() => return Err(format_wda_capture_err(err)),
            Err(err) if err.is_stale_session() => {
                tracing::warn!(
                    "ios_usb {serial}: WDA snapshot limit update failed with stale session {} ({err}); recreating session",
                    session.sid
                );
                session.retried_stale = true;
                session.sid = self.fresh_session().await?;
                match self
                    .set_mode(&session.sid, SnapshotMode::FullTree, HTTP_TIMEOUT)
                    .await
                {
                    Ok(applied) => session.full_tree = applied,
                    Err(err2) => {
                        tracing::warn!(
                            "ios_usb {serial}: failed to raise WDA snapshot limits for fresh session {} ({err2}); proceeding with current settings",
                            session.sid
                        );
                    }
                }
            }
            Err(err) => {
                tracing::warn!(
                    "ios_usb {serial}: failed to raise WDA snapshot limits before /source ({err}); proceeding with current settings"
                );
            }
        }
        Ok(())
    }

    async fn read_source(&self, sid: &str) -> Result<String, WdaHttpError> {
        wda_source(self.provider, self.pool, self.port, sid, UI_TREE_TIMEOUT).await
    }

    /// `GET /source`, retried once on a fresh session after a stale-session
    /// error unless the session was already recreated.
    async fn source(&self, session: &mut TreeSession) -> Result<String, String> {
        let serial = self.serial;
        let first_err = match self.read_source(&session.sid).await {
            Ok(xml) => return Ok(xml),
            Err(err) => err,
        };
        if first_err.is_code_41() {
            return Err(format_wda_capture_err(first_err));
        }
        if first_err.timed_out || !first_err.is_stale_session() || session.retried_stale {
            return Err(format!("WDA source failed: {first_err}"));
        }
        tracing::warn!(
            "ios_usb {serial}: WDA /source failed with stale session {} ({first_err}); recreating session and retrying once",
            session.sid
        );
        session.sid = self.fresh_session().await?;
        session.full_tree = match self
            .set_mode(&session.sid, SnapshotMode::FullTree, HTTP_TIMEOUT)
            .await
        {
            Ok(applied) => applied,
            Err(err) => {
                tracing::warn!(
                    "ios_usb {serial}: failed to raise WDA snapshot limits for retried session {} ({err}); proceeding with current settings",
                    session.sid
                );
                false
            }
        };
        self.read_source(&session.sid).await.map_err(|e| {
            if e.is_code_41() {
                format_wda_capture_err(e)
            } else {
                format!("WDA source failed: {e}")
            }
        })
    }

    /// Put the fast interactive `1 / 1` limits back; when that fails, mark
    /// the session unconfigured so the next action re-applies them.
    async fn restore_limits(&self, session: &TreeSession) {
        if !session.full_tree {
            return;
        }
        if let Err(err) = self
            .set_mode(&session.sid, SnapshotMode::Interactive, PROBE_TIMEOUT)
            .await
        {
            tracing::warn!(
                "ios_usb {}: failed to restore interactive WDA snapshot limits (1/1) after /source ({err}); will re-apply on next action",
                self.serial
            );
            with_state(|st| st.unmark_session_configured(self.serial, self.route, &session.sid));
        }
    }
}
