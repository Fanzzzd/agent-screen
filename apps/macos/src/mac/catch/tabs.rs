use crate::mac::{ax, cg, windows};
use crate::model::{DisplayId, WindowTarget};
use agent_screen_model::arrangement::effective_agent_display;
use agent_screen_model::launch::{TabHost, native_tab_group, tab_host};
use objc2_application_services::AXUIElement;
use parking_lot::Mutex;
use std::collections::HashSet;
use std::sync::Arc;

#[derive(Clone, Copy)]
pub(crate) struct BlockedTab {
    pub host: WindowTarget,
    pub display: Option<DisplayId>,
    pub closed: bool,
}

#[derive(Default)]
struct Snapshot {
    hosts: Vec<TabHost>,
    existing: HashSet<u32>,
    blocked: Mutex<Option<BlockedTab>>,
}

#[derive(Clone, Default)]
pub(crate) struct TabGuard(Arc<Snapshot>);

impl TabGuard {
    pub(crate) fn new(hosts: Vec<TabHost>, existing: &HashSet<u32>) -> Self {
        if hosts.iter().all(|h| h.on_destination) {
            return Self::default();
        }
        Self(Arc::new(Snapshot {
            hosts,
            existing: existing.clone(),
            blocked: Mutex::default(),
        }))
    }

    pub(crate) fn blocked(&self) -> Option<BlockedTab> {
        *self.0.blocked.try_lock()?
    }

    pub(crate) fn finish_check(&self) -> Option<BlockedTab> {
        *self.0.blocked.lock()
    }

    pub(crate) fn blocks(&self, new: WindowTarget) -> bool {
        self.inspect(new, None)
    }

    pub(super) fn allows(&self, pid: i32, window: &AXUIElement) -> bool {
        self.0.hosts.is_empty()
            || ax::window_id(window).is_some_and(|window_id| {
                !self.inspect(WindowTarget { pid, window_id }, Some(window))
            })
    }

    fn inspect(&self, new: WindowTarget, element: Option<&AXUIElement>) -> bool {
        let snapshot = &*self.0;
        if snapshot.hosts.is_empty() {
            return false;
        }
        let mut blocked = snapshot.blocked.lock();
        if blocked.is_some() || snapshot.hosts.iter().any(|h| h.target == new) {
            return true;
        }
        let Some(frame) = cg::routing_window_bounds(new).or_else(|| element.and_then(ax::frame))
        else {
            return true;
        };
        let host = tab_host(
            &snapshot.hosts,
            new,
            frame,
            |id| cg::on_screen_window_frame(id).is_some(),
            || match element {
                Some(w) => has_tabs(w),
                None => ax::window_element(new).is_some_and(|w| has_tabs(&w)),
            },
        );
        let Some(host) = host else {
            return false;
        };
        let display = snapshot
            .hosts
            .iter()
            .find(|h| h.target == host)
            .and_then(|old| {
                effective_agent_display(
                    &old.bounds,
                    &windows::online_display_areas(),
                    windows::recorded_owner(host.window_id),
                )
                .map(|(id, _)| id)
            });
        let closed = !snapshot.existing.contains(&new.window_id) && close_tab(new, host);
        *blocked = Some(BlockedTab {
            host,
            display,
            closed,
        });
        true
    }
}

fn has_tabs(window: &AXUIElement) -> bool {
    ax::elements_attribute(window, "AXChildren")
        .iter()
        .any(|group| {
            if ax::string_attribute(group, "AXRole").as_deref() != Some("AXTabGroup") {
                return false;
            }
            let roles: Vec<_> = ax::elements_attribute(group, "AXChildren")
                .iter()
                .filter_map(|child| ax::string_attribute(child, "AXSubrole"))
                .collect();
            native_tab_group(roles.iter().map(String::as_str))
        })
}

fn close_tab(new: WindowTarget, host: WindowTarget) -> bool {
    if ax::close(new).is_err() {
        return false;
    }
    for _ in 0..10 {
        let on = cg::on_screen_ids();
        if !on.contains(&new.window_id) && on.contains(&host.window_id) {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    false
}
