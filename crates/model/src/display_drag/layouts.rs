use super::{Draft, Rect, Tile, valid};
use crate::inventory::{Class, Inventory};
#[cfg(not(test))]
use crate::prelude::*;
use alloc::collections::BTreeMap;
use serde::{Deserialize, Serialize};

/// A validated arrangement keyed by stable display UUIDs.
#[derive(Clone, Serialize, Deserialize)]
pub struct Layout(BTreeMap<String, [f64; 4]>);

/// The last applied arrangement for each of the 32 most recent sets of
/// user screens. Display IDs can change when a screen reconnects.
#[derive(Clone, Default, Serialize)]
pub struct Layouts(Vec<Layout>);

impl<'de> Deserialize<'de> for Layouts {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct LayoutsVisitor;

        impl<'de> serde::de::Visitor<'de> for LayoutsVisitor {
            type Value = Layouts;

            fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.write_str("a sequence of saved display layouts")
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                let mut out = Vec::new();
                while let Some(layout) = seq.next_element::<Layout>()? {
                    if out.len() < Layouts::MAX
                        && !out
                            .iter()
                            .any(|old: &Layout| old.0.keys().eq(layout.0.keys()))
                    {
                        out.push(layout);
                    }
                }
                Ok(Layouts(out))
            }
        }

        deserializer.deserialize_seq(LayoutsVisitor)
    }
}

impl Layout {
    /// Capture only a settled draft for the current, unmirrored screens.
    pub fn capture(draft: &Draft, inventory: &Inventory) -> Option<Self> {
        if draft.drag().is_some() {
            return None;
        }
        let tiles = draft.applied();
        if tiles.len() < 2
            || inventory.count(Class::User) != tiles.len()
            || inventory.count(Class::MirrorSecondary) != 0
            || !valid(&tiles)
        {
            return None;
        }
        let mut result = BTreeMap::new();
        for tile in tiles {
            let screen = inventory.get(tile.id)?;
            let r = tile.rect;
            if screen.class != Class::User
                || !screen.active
                || screen.uuid.is_empty()
                || (r.width, r.height) != (screen.bounds.width, screen.bounds.height)
                || result
                    .insert(screen.uuid.clone(), [r.x, r.y, r.width, r.height])
                    .is_some()
            {
                return None;
            }
        }
        Some(Self(result))
    }
}

impl Layouts {
    /// Maximum number of saved screen-set layouts retained.
    pub const MAX: usize = 32;

    /// Decode a saved layouts record, enforcing [`Self::MAX`] and rejecting
    /// malformed JSON.
    pub fn from_json(text: &str) -> Option<Self> {
        serde_json::from_str(text).ok()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Replace only this set's positions after Apply succeeds.
    pub fn remember(&mut self, next: Layout) {
        self.0.retain(|old| !old.0.keys().eq(next.0.keys()));
        self.0.insert(0, next);
        self.0.truncate(Self::MAX);
    }

    /// Return an editable draft for the same screens at the same sizes.
    /// The caller still has to apply it.
    pub fn recalled(&self, draft: &Draft, inventory: &Inventory) -> Option<Draft> {
        if draft.changed() || self.0.is_empty() {
            return None;
        }
        let current = Layout::capture(draft, inventory)?;
        let saved = self
            .0
            .iter()
            .find(|old| old.0.keys().eq(current.0.keys()))?;
        let mut next = draft.clone();
        let mut main = None;
        for Tile { id, rect } in &mut next.tiles {
            let [x, y, w, h] = *saved.0.get(&inventory.get(*id)?.uuid)?;
            if (rect.width, rect.height) != (w, h)
                || ![x, y]
                    .iter()
                    .all(|v| v.is_finite() && v.fract() == 0. && v.abs() <= f64::from(i32::MAX))
            {
                return None;
            }
            *rect = Rect::new(x, y, w, h);
            if x == 0. && y == 0. {
                main = Some(*id);
            }
        }
        next.main = main?;
        (next.changed() && valid(&next.tiles)).then_some(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inventory::tests::display;

    #[test]
    fn unfinished_drags_and_stale_screen_sizes_cannot_replace_saved_positions() {
        let mut inv = Inventory::new(vec![
            display(1, Class::User, 0., 0., 100., 100.),
            display(2, Class::User, 100., 0., 100., 100.),
        ]);
        let mut draft = Draft::new(
            inv.displays
                .iter()
                .map(|d| Tile {
                    id: d.id,
                    rect: d.bounds,
                })
                .collect(),
            Some(1),
        );
        draft.begin(2);
        draft.drag_to((0., 100.));
        assert!(Layout::capture(&draft, &inv).is_none());
        draft.end();
        inv.displays[1].bounds.width = 200.;
        assert!(Layout::capture(&draft, &inv).is_none());
    }

    #[test]
    fn recall_remaps_ids_and_main_without_touching_live_screens() {
        let mut inv = Inventory::new(vec![
            display(1, Class::User, 0., 0., 100., 100.),
            display(2, Class::User, 100., 0., 100., 100.),
            display(3, Class::Ours, 200., -100., 100., 100.),
        ]);
        let draft = |inv: &Inventory| {
            Draft::new(
                inv.displays
                    .iter()
                    .filter(|d| d.class == Class::User)
                    .map(|d| Tile {
                        id: d.id,
                        rect: d.bounds,
                    })
                    .collect(),
                Some(1),
            )
        };
        let mut layouts = Layouts::default();
        let mut saved = draft(&inv);
        saved.set_main(2);
        layouts.remember(Layout::capture(&saved, &inv).unwrap());
        inv.displays[1].id = 8;
        inv.displays.reverse();
        let live = draft(&inv);
        let next = layouts.recalled(&live, &inv).unwrap();
        assert_eq!(next.main(), 8);
        assert_eq!(next.applied()[0].rect.x, 0.);
        assert_eq!(next.live(), live.live());
        assert!(layouts.recalled(&next, &inv).is_none());
        inv.displays[1].bounds.width = 200.;
        assert!(layouts.recalled(&draft(&inv), &inv).is_none());
        inv.displays[1].bounds.width = 100.;
        inv.displays[1].uuid.clear();
        assert!(layouts.recalled(&live, &inv).is_none());
        assert!(Layout::capture(&live, &inv).is_none());
    }
}
