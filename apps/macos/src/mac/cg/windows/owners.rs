//! Which app owns each window, read again only when the window ids change.
//! WindowServer lists ids in a fraction of the time it describes windows.

use super::{ALL_BUT_DESKTOP, list_raw, ordered_ids};
use objc2_core_graphics::CGWindowListOption;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// How long an unchanged set of ids vouches for the owners read with it.
const OWNERS_AGE: Duration = Duration::from_secs(2);

struct Listing {
    /// Sorted, and listed before `owners` was read: a window that came in
    /// between makes the next look differ.
    ids: Vec<u32>,
    at: Instant,
    owners: HashMap<u32, i32>,
}

impl Listing {
    fn serves(&self, ids: &[u32], now: Instant) -> bool {
        !ids.is_empty() && self.ids == ids && now < self.at + OWNERS_AGE
    }
}

struct Owners {
    option: CGWindowListOption,
    last: Mutex<Option<Listing>>,
}

static EVERY: Owners = Owners::new(CGWindowListOption::OptionAll);
static BUT_DESKTOP: Owners = Owners::new(ALL_BUT_DESKTOP);

impl Owners {
    const fn new(option: CGWindowListOption) -> Self {
        Self {
            option,
            last: Mutex::new(None),
        }
    }

    fn read<R>(&self, take: impl FnOnce(&HashMap<u32, i32>) -> R) -> Option<R> {
        self.read_with(ordered_ids(self.option), || read_owners(self.option), take)
    }

    fn read_with<R>(
        &self,
        mut ids: Vec<u32>,
        describe: impl FnOnce() -> Option<HashMap<u32, i32>>,
        take: impl FnOnce(&HashMap<u32, i32>) -> R,
    ) -> Option<R> {
        ids.sort_unstable();
        let at = Instant::now();
        if let Some(listing) = &*self.last.lock()
            && listing.serves(&ids, at)
        {
            return Some(take(&listing.owners));
        }
        let mut owners = describe()?;
        // One that opened after the ids were listed may be gone by the next look,
        // which would then find the same ids.
        // No ids means that listing failed, which says nothing about the owners.
        if !ids.is_empty() {
            owners.retain(|id, _| ids.binary_search(id).is_ok());
        }
        let taken = take(&owners);
        if !ids.is_empty() {
            *self.last.lock() = Some(Listing { ids, at, owners });
        }
        Some(taken)
    }
}

fn read_owners(option: CGWindowListOption) -> Option<HashMap<u32, i32>> {
    let mut owners = HashMap::new();
    list_raw(option, 0, |pid, id, _, _, _| {
        owners.insert(id, pid);
    })
    .then_some(owners)
}

/// Every window of `pid`, on screen or not, sorted.
pub(crate) fn window_ids_of(pid: i32) -> Vec<u32> {
    EVERY
        .read(|owners| {
            let mut ids: Vec<u32> = owners
                .iter()
                .filter_map(|(&id, &owner)| (owner == pid).then_some(id))
                .collect();
            ids.sort_unstable();
            ids
        })
        .unwrap_or_default()
}

/// The app that owns each window in the entire window list. Unlike the
/// targeted lookup, this includes an app whose window the window manager hid.
pub(crate) fn window_owners() -> Option<HashMap<u32, i32>> {
    read_owners(ALL_BUT_DESKTOP)
}

/// `window_owners` for looking often: read again when a window opened or
/// closed, or after `OWNERS_AGE`.
pub(crate) fn recent_window_owners() -> Option<HashMap<u32, i32>> {
    BUT_DESKTOP.read(Clone::clone)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owners_serve_the_same_windows_for_a_while() {
        let at = Instant::now();
        let listing = Listing {
            ids: vec![1, 2, 3],
            at,
            owners: HashMap::new(),
        };
        assert!(listing.serves(&[1, 2, 3], at));
        assert!(!listing.serves(&[1, 2, 3, 4], at), "a window opened");
        assert!(!listing.serves(&[1, 3], at), "a window closed");
        assert!(!listing.serves(&[1, 2, 4], at), "one closed, one opened");
        assert!(!listing.serves(&[1, 2, 3], at + OWNERS_AGE), "too old");
    }

    #[test]
    fn no_ids_vouch_for_nothing() {
        let at = Instant::now();
        let listing = Listing {
            ids: Vec::new(),
            at,
            owners: HashMap::new(),
        };
        assert!(!listing.serves(&[], at), "a failed listing has no ids");
    }

    #[test]
    fn a_failed_id_listing_keeps_the_described_owners() {
        let owners = Owners::new(ALL_BUT_DESKTOP);
        let described = HashMap::from([(7, 99)]);
        assert_eq!(
            owners.read_with(vec![7], || Some(described.clone()), Clone::clone),
            Some(described.clone())
        );
        assert_eq!(
            owners.read_with(Vec::new(), || Some(described.clone()), Clone::clone),
            Some(described.clone())
        );
        assert_eq!(
            owners.read_with(
                vec![7],
                || panic!("a failed id listing must not evict cached owners"),
                Clone::clone
            ),
            Some(described)
        );
    }
}
