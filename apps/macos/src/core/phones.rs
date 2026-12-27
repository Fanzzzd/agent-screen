use super::Core;
use crate::model::Owner;
use agent_screen_model::phone::{PhoneId, PhonePlatform};
use gpui::Context;
use rustc_hash::FxHashSet;

impl Core {
    /// Queue a user approval card for an agent asking to control a phone.
    #[expect(
        clippy::too_many_arguments,
        reason = "phone access card enqueue stores phone metadata, session identity, and reason"
    )]
    pub(crate) fn enqueue_phone_access(
        &mut self,
        phone_id: PhoneId,
        phone_name: String,
        platform: PhonePlatform,
        is_physical: bool,
        owner: Owner,
        held_by: Option<String>,
        kept_note: bool,
        reason: Option<String>,
        cx: &mut Context<Self>,
    ) -> (u64, futures::channel::oneshot::Receiver<Option<PhoneId>>) {
        let req_id = self.phones.enqueue_request(
            phone_id,
            phone_name,
            platform,
            is_physical,
            owner,
            held_by,
            kept_note,
            reason,
        );
        let (tx, rx) = futures::channel::oneshot::channel();
        self.phone_access_waiters.insert(req_id, tx);
        cx.notify();
        (req_id, rx)
    }

    pub(crate) fn next_phone_candidate(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(ids) = self.catalog.lookups.get_mut(&id) else {
            return;
        };
        let Some(req) = self.phones.requests.iter_mut().find(|r| r.id == id) else {
            return;
        };
        if ids.len() < 2 {
            return;
        }
        ids.rotate_left(1);
        let Some(p) = self.catalog.found.get(&ids[0].id) else {
            return;
        };
        req.phone_id.clone_from(&p.id);
        req.phone_name.clone_from(&p.name);
        req.platform = p.platform;
        req.is_physical = p.is_physical;
        cx.notify();
    }

    /// Answer a pending phone access approval card (`allow = true` or `false`).
    pub(crate) fn answer_phone_access(
        &mut self,
        request_id: u64,
        allow: bool,
        cx: &mut Context<Self>,
    ) -> Option<PhoneId> {
        let req = self.phones.take_request(request_id)?;
        let offered = self.catalog.lookups.remove(&request_id);
        let lookup = offered.is_some();
        let tx = self.phone_access_waiters.remove(&request_id);
        let granted = match (allow, offered) {
            (false, _) => None,
            (true, None) => Some(req.phone_id.clone()),
            (true, Some(offered)) => offered
                .iter()
                .find(|asked| asked.id == req.phone_id && self.catalog.still(asked))
                .and_then(|asked| self.add_requested(&asked.id, cx)),
        };
        if !allow && !lookup {
            self.phones.kept.insert(req.phone_id.clone());
        }
        if let Some(tx) = tx {
            tx.send(granted).ok();
        }
        cx.notify();
        Some(req.phone_id)
    }

    /// Cancel a timed-out or withdrawn phone access request without marking the phone Kept.
    pub(crate) fn cancel_phone_access(&mut self, request_id: u64, cx: &mut Context<Self>) {
        self.catalog.lookups.remove(&request_id);
        self.phones.take_request(request_id);
        self.phone_access_waiters.remove(&request_id);
        cx.notify();
    }

    pub(crate) fn take_over_phone(&mut self, phone_id: &str, cx: &mut Context<Self>) -> bool {
        if self.phones.begin_takeover(phone_id) {
            cx.notify();
            true
        } else {
            false
        }
    }

    pub(crate) fn hand_back_phone(&mut self, phone_id: &str, cx: &mut Context<Self>) -> bool {
        if self.phones.end_takeover(phone_id) {
            self.wake_phone_control(phone_id, &serde_json::json!({ "event": "handedBack" }));
            cx.notify();
            true
        } else {
            false
        }
    }

    /// Continue on a phone's Help Card, or the agent relaying the user's
    /// answer: the Help Request ends, and a Takeover with it, and the
    /// agent's wait hears the hand-back.
    pub(crate) fn continue_phone(&mut self, phone_id: &str, cx: &mut Context<Self>) -> bool {
        let helped = self.phones.clear_help(phone_id);
        let handed = self.phones.end_takeover(phone_id);
        if helped || handed {
            self.wake_phone_control(phone_id, &serde_json::json!({ "event": "handedBack" }));
            cx.notify();
        }
        helped || handed
    }

    pub(crate) fn disconnect_phone(
        &mut self,
        phone_id: &str,
        by_user: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let had = self.phones.detach(phone_id, by_user);
        // The user may still watch it in the Viewer or Peek: their
        // tunnel stays until those close (`Shell::stop_phone_subscriber`).
        if !self.phone_streams.read(cx).wanted(phone_id) {
            crate::phone::released(phone_id);
        }
        if had {
            let event = if by_user {
                "disconnectedByUser"
            } else {
                "disconnected"
            };
            self.wake_phone_control(phone_id, &serde_json::json!({ "event": event }));
            cx.notify();
        }
        had
    }

    /// Fail any access waiters whose requests were removed with their phone.
    pub(super) fn fail_stale_access_waiters(&mut self) {
        let active_reqs: FxHashSet<u64> = self.phones.requests.iter().map(|r| r.id).collect();
        let stale: Vec<u64> = self
            .phone_access_waiters
            .keys()
            .copied()
            .filter(|id| !active_reqs.contains(id))
            .collect();
        for req_id in stale {
            self.catalog.lookups.remove(&req_id);
            if let Some(tx) = self.phone_access_waiters.remove(&req_id) {
                tx.send(None).ok();
            }
        }
    }

    pub(crate) fn wait_for_phone_control(
        &mut self,
        phone_id: PhoneId,
    ) -> futures::channel::oneshot::Receiver<serde_json::Value> {
        let (tx, rx) = futures::channel::oneshot::channel();
        self.phone_control_waiters
            .entry(phone_id)
            .or_default()
            .push(tx);
        rx
    }

    pub(crate) fn wake_phone_control(&mut self, phone_id: &str, payload: &serde_json::Value) {
        if let Some(waiters) = self.phone_control_waiters.remove(phone_id) {
            for tx in waiters {
                tx.send(payload.clone()).ok();
            }
        }
    }

    pub(super) fn release_phone_connection(&mut self, connection: u64, cx: &mut Context<Self>) {
        let cancelled_reqs: Vec<u64> = self
            .phones
            .requests
            .iter()
            .filter(|r| r.owner.connection == connection)
            .map(|r| r.id)
            .collect();
        let released = self.phones.release_connection(connection);
        for req_id in &cancelled_reqs {
            self.catalog.lookups.remove(req_id);
            if let Some(tx) = self.phone_access_waiters.remove(req_id) {
                tx.send(None).ok();
            }
        }
        for id in &released {
            if !self.phone_streams.read(cx).wanted(id) {
                crate::phone::released(id);
            }
            self.wake_phone_control(id, &serde_json::json!({ "event": "disconnected" }));
        }
        if !released.is_empty() || !cancelled_reqs.is_empty() {
            cx.notify();
        }
    }
}
