use super::Rect;
#[cfg(not(test))]
use crate::prelude::*;
use alloc::collections::BTreeMap;

/// A Help Request carries at most this many steps, each at most this long:
/// the user reads them beside the display while doing them.
pub const HELP_STEPS: usize = 5;
pub const HELP_STEP_CHARS: usize = 160;

/// A Help Request's steps, trimmed; why they can't be shown otherwise.
pub fn help_steps(steps: Vec<String>) -> Result<Vec<String>, String> {
    if steps.len() > HELP_STEPS {
        return Err(format!("give at most {HELP_STEPS} steps"));
    }
    steps
        .into_iter()
        .map(|step| {
            let step = step.trim();
            if step.is_empty() {
                Err("a step is empty".to_string())
            } else if step.chars().count() > HELP_STEP_CHARS {
                Err(format!("keep each step under {HELP_STEP_CHARS} characters"))
            } else {
                Ok(step.to_string())
            }
        })
        .collect()
}

/// Which apps a recording of a display hears: those whose every window is
/// on it. macOS separates audio by app, not by window, so an app with a
/// window anywhere else, such as the user's own browser, is left out
/// rather than let the user's sound in. A window is on the display when
/// it is on screen and its center is there; any other window, hidden and
/// minimized ones included, is elsewhere. `windows` is each window's app
/// (pid), global bounds and whether it is on screen. Returns the apps heard
/// and the apps with a window on the display that are left out.
pub fn heard_apps(
    windows: &[(i32, Rect, bool)],
    display: &Rect,
) -> (
    alloc::collections::BTreeSet<i32>,
    alloc::collections::BTreeSet<i32>,
) {
    use alloc::collections::BTreeSet;
    let here = |(_, b, shown): &&(i32, Rect, bool)| *shown && display.contains(b.mid());
    let on: BTreeSet<i32> = windows.iter().filter(here).map(|w| w.0).collect();
    let elsewhere: BTreeSet<i32> = windows.iter().filter(|w| !here(w)).map(|w| w.0).collect();
    on.iter().copied().partition(|pid| !elsewhere.contains(pid))
}

/// The serial for a new display: the lowest from `first` that no display
/// holds. macOS keeps a `ColorSync` record for every display serial it has
/// seen, and `WindowServer` reads all of them once per online display each
/// time displays change, giving up after 50 ms and asking again every 5 s.
/// Counting serials up grows that list without end; reusing them bounds it
/// to the most displays held at once.
pub fn lowest_free_serial(first: u32, taken: &alloc::collections::BTreeSet<u32>) -> u32 {
    (first..=u32::MAX)
        .find(|serial| !taken.contains(serial))
        .expect("a free serial")
}

/// Serials from an instance's first that each keep one display size
/// (`SerialSizes`), within the ones `ColorSync` reclaim keeps (16).
pub const SIZE_SLOTS: u32 = 8;

/// The size each serial of an instance was last leased for, in points,
/// with when (seconds since 1970). `WindowServer` keeps one stored
/// arrangement per set of display identities, and a serial is part of a
/// display's identity: a serial leased at one size, then another, has its
/// set's arrangement replaced each time, and macOS mirrors the next
/// display of the first size again (#220). One serial per size keeps each
/// size's arrangement, at the cost of a `ColorSync` record per size (at
/// most `SIZE_SLOTS`).
#[derive(Clone, Default, PartialEq, Debug)]
pub struct SerialSizes {
    pub serials: BTreeMap<u32, ((u32, u32), u64)>,
}

impl SerialSizes {
    /// The serial for a new display of `size` from `first`, none of
    /// `taken`: a free one last leased at this size; else one never
    /// leased; else the one leased longest ago, which costs that size its
    /// arrangement, unless a display of this size is held already, as a
    /// second spare of the default size would be; else, as past
    /// `SIZE_SLOTS` held at once, the lowest free past the slots.
    pub fn serial_for(
        &self,
        first: u32,
        taken: &alloc::collections::BTreeSet<u32>,
        size: (u32, u32),
    ) -> u32 {
        let free: Vec<u32> = (first..first + SIZE_SLOTS)
            .filter(|s| !taken.contains(s))
            .collect();
        free.iter()
            .copied()
            .find(|s| self.serials.get(s).is_some_and(|&(z, _)| z == size))
            .or_else(|| free.iter().copied().find(|s| !self.serials.contains_key(s)))
            .or_else(|| {
                let held = taken
                    .iter()
                    .any(|s| self.serials.get(s).is_some_and(|&(z, _)| z == size));
                free.iter()
                    .copied()
                    .filter(|_| !held)
                    .min_by_key(|s| self.serials.get(s).map_or(0, |&(_, t)| t))
            })
            .unwrap_or_else(|| lowest_free_serial(first + SIZE_SLOTS, taken))
    }

    /// `serial` was leased for `size` at `at`.
    pub fn leased(&mut self, serial: u32, size: (u32, u32), at: u64) {
        self.serials.insert(serial, (size, at));
    }

    pub fn to_json(&self) -> serde_json::Value {
        let rows: Vec<[u64; 4]> = self
            .serials
            .iter()
            .map(|(&s, &((w, h), t))| [s.into(), w.into(), h.into(), t])
            .collect();
        serde_json::json!({ "serials": rows })
    }

    /// None for anything but what `to_json` writes.
    pub fn from_json(value: &serde_json::Value) -> Option<Self> {
        let mut out = Self::default();
        for row in value.get("serials")?.as_array()? {
            let n = |i: usize| -> Option<u32> { row.get(i)?.as_u64()?.try_into().ok() };
            let at = row.get(3)?.as_u64()?;
            if row.as_array()?.len() != 4 {
                return None;
            }
            out.serials.insert(n(0)?, ((n(1)?, n(2)?), at));
        }
        Some(out)
    }
}

/// An instance's `serials` record as the app keeps it in memory: only its
/// instance writes it, so the copy is the record once it was read. A read
/// that failed is never kept as an empty record, which the next save
/// would write over the stored history: the next lease reads again.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct SerialBook(Option<SerialSizes>);

impl SerialBook {
    pub const fn new() -> Self {
        Self(None)
    }

    /// Read the stored record with `load` unless it was read already.
    /// False when it can't be read now.
    pub fn load<E>(&mut self, load: impl FnOnce() -> Result<Option<SerialSizes>, E>) -> bool {
        if self.0.is_none() {
            self.0 = load().ok().map(Option::unwrap_or_default);
        }
        self.0.is_some()
    }

    /// The serial for a display of `size` (`SerialSizes::serial_for`),
    /// noted as leased at `at`. `load` reads the stored record: `Ok(None)`
    /// when none was saved, `Err` when it can't be read now; it runs only
    /// until a read works.
    pub fn lease<E>(
        &mut self,
        load: impl FnOnce() -> Result<Option<SerialSizes>, E>,
        first: u32,
        taken: &alloc::collections::BTreeSet<u32>,
        size: (u32, u32),
        at: u64,
    ) -> u32 {
        self.load(load);
        match &mut self.0 {
            Some(sizes) => {
                let serial = sizes.serial_for(first, taken, size);
                sizes.leased(serial, size, at);
                serial
            }
            None => SerialSizes::default().serial_for(first, taken, size),
        }
    }

    /// Whether the stored record was read.
    pub fn is_loaded(&self) -> bool {
        self.0.is_some()
    }
}
