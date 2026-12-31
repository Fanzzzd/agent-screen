//! A live element target bound to its snapshot stamp and display takeover count.

use super::{ElementTable, map_uia_error};
use crate::core::backend::HostBackend;
use crate::core::{CoreError, WindowsCore};
use crate::win::ccd::ScreenRect;
use crate::win::uia::{
    UiaElementEntry, UiaError, control_type_role, face, find_node_by_runtime_id,
};
use crate::win::windows::window_belongs_to_display;
use agent_screen_model::numbers::{Live, Sent, Stamp};
use parking_lot::Mutex;
use std::collections::HashSet;

use super::Outgoing;

#[derive(Clone)]
pub(in crate::core) struct Target {
    pub(super) hwnd: u64,
    pub(super) display: u64,
    pub(super) bounds: ScreenRect,
    pub(super) entry: UiaElementEntry,
    pub(super) stamp: Stamp,
    /// The display's Takeovers when the action began.
    pub(super) takeovers: u64,
}

impl Target {
    /// Its window and element now. `seen` is the control type and name the app just told, or
    /// `None` where it must not be asked again.
    pub(super) fn live(
        &self,
        backend: &dyn HostBackend,
        seen: Option<(i32, &str)>,
    ) -> Result<Live, UiaError> {
        let win = backend
            .inspect_window(self.hwnd)
            .filter(|w| {
                w.visible
                    && !w.cloaked
                    && !w.minimized
                    && window_belongs_to_display(w.bounds, self.bounds)
            })
            .ok_or_else(|| self.stale())?;
        Ok(Live {
            face: seen.map_or_else(
                || self.stamp.face().clone(),
                |(role, name)| face(control_type_role(role), name),
            ),
            title: Some(win.title),
        })
    }

    pub(super) fn stale(&self) -> UiaError {
        UiaError::ElementStale(self.entry.index)
    }

    pub(super) fn check(
        &self,
        tables: &mut ElementTable,
        live: &Live,
        own_delivery: bool,
    ) -> Result<(), UiaError> {
        let key = (self.display, self.hwnd);
        let numbers = tables.tables.get_mut(&key).ok_or_else(|| self.stale())?;
        let ids = &mut numbers.ids;
        let table_ok = if own_delivery {
            ids.check_delivering(self.entry.index, &live.face, live.title.as_deref())
        } else {
            ids.check(self.entry.index, &live.face, live.title.as_deref())
        };
        table_ok.map_err(|_| self.stale())?;
        let stamp_ok = if own_delivery {
            self.stamp.clone().delivering().check(live)
        } else {
            self.stamp.check(live)
        };
        stamp_ok.map_err(|_| self.stale())
    }

    /// Let input to it start with `go` if it still is what the agent saw and
    /// the user has not taken over since the action began, even if they have
    /// handed back by now: some numbers outlive that, such as a named
    /// button's. A Takeover waits for this, so it either stops the input or
    /// comes after its start.
    pub(super) fn admit<R>(
        &self,
        takeovers: &Mutex<HashSet<u64>>,
        tables: &Mutex<ElementTable>,
        live: &Live,
        go: impl FnOnce(&mut ElementTable) -> Result<R, UiaError>,
    ) -> Result<R, UiaError> {
        self.admit_unless_over(takeovers, tables, |tables| {
            self.check(tables, live, false)?;
            go(tables)
        })
    }

    /// As [`Self::admit`], for input that already changed the element.
    pub(super) fn admit_unless_over<R>(
        &self,
        takeovers: &Mutex<HashSet<u64>>,
        tables: &Mutex<ElementTable>,
        go: impl FnOnce(&mut ElementTable) -> Result<R, UiaError>,
    ) -> Result<R, UiaError> {
        // Locked in the order `set_takeover` does.
        let takeovers = takeovers.lock();
        if takeovers.contains(&self.display) {
            return Err(self.stale());
        }
        let mut tables = tables.lock();
        if tables.takeovers(self.display) != self.takeovers {
            return Err(self.stale());
        }
        go(&mut tables)
    }

    /// The last look before a click on it that does `what` goes out to
    /// `hwnd`. The click is on its way before any other action can pass.
    pub(in crate::core) fn pointer(
        &self,
        core: &WindowsCore,
        hwnd: u64,
        what: Sent,
    ) -> Result<Outgoing, CoreError> {
        if hwnd != self.hwnd {
            return Err(map_uia_error(self.stale()));
        }
        let read = core
            .backend
            .read_window_uia_tree(hwnd)
            .map_err(map_uia_error)?;
        let node = find_node_by_runtime_id(&read.root, &self.entry.runtime_id)
            .filter(|n| n.bounds == self.entry.bounds)
            .ok_or_else(|| map_uia_error(self.stale()))?;
        let live = self
            .live(core.backend.as_ref(), Some((node.control_type, &node.name)))
            .map_err(map_uia_error)?;
        self.admit(&core.takeover_displays, &core.elements, &live, |tables| {
            Ok(tables.outgoing(&core.elements, self.display, what, Some(hwnd)))
        })
        .map_err(map_uia_error)
    }
}
