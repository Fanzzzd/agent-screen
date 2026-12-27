//! Every online display, sorted into what the user owns and what is
//! hidden from them: Agent Displays of any instance, `AeroSpace`'s closet and
//! mirror secondaries. The Displays window draws only `ui_tiles`; Universal
//! Control counts `uc_set`. Pure: the app classifies each display from its
//! hardware ids and hands the list over.

use crate::arrangement::Side;
use crate::model::{DisplayId, DisplayRole, Rect};
#[cfg(not(test))]
use crate::prelude::*;

/// What a display is to the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Class {
    /// One of the user's own screens, a Sidecar iPad included.
    User,
    /// An Agent Display, Spare or filler of this instance.
    Ours,
    /// An Agent Display of another Agent Screen instance.
    OtherInstance,
    /// `AeroSpace`'s closet (vendor 0x4145, model 1).
    Closet,
    /// A user display that shows another display's content.
    MirrorSecondary,
}

impl Class {
    pub const ALL: [Self; 5] = [
        Self::User,
        Self::Ours,
        Self::OtherInstance,
        Self::Closet,
        Self::MirrorSecondary,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Ours => "ours",
            Self::OtherInstance => "other-instance",
            Self::Closet => "closet",
            Self::MirrorSecondary => "mirror-secondary",
        }
    }

    /// Whether the user never sees it as a screen of theirs.
    pub fn hidden(self) -> bool {
        matches!(self, Self::Ours | Self::OtherInstance | Self::Closet)
    }
}

/// Agent Screen's vendor number, every instance's.
pub const AGENT_VENDOR: u32 = 0x5353;
pub const AGENT_PRODUCT: u32 = 1;
/// `AeroSpace`'s closet: this vendor with model 1.
pub const CLOSET_VENDOR: u32 = 0x4145;

/// Only query CoreGraphics for a model when the vendor could be a hidden
/// display. Keep the old protection for an unknown Agent Screen model (0).
pub fn hardware_role(vendor: u32, model: impl Fn() -> u32) -> DisplayRole {
    match vendor {
        AGENT_VENDOR if matches!(model(), 0 | AGENT_PRODUCT) => DisplayRole::Agent,
        CLOSET_VENDOR if model() == 1 => DisplayRole::Closet,
        _ => DisplayRole::User,
    }
}

/// The class of a display from its hardware ids. `ours` says it is one of
/// this instance's displays or fillers; `mirror_of` names the display it
/// mirrors.
pub fn classify(vendor: u32, model: u32, ours: bool, mirror_of: Option<DisplayId>) -> Class {
    if ours {
        return Class::Ours;
    }
    match hardware_role(vendor, || model) {
        DisplayRole::Agent => Class::OtherInstance,
        DisplayRole::Closet => Class::Closet,
        DisplayRole::User if mirror_of.is_some() => Class::MirrorSecondary,
        DisplayRole::User => Class::User,
    }
}

/// One online display as the app read it.
#[derive(Clone, Debug, PartialEq)]
pub struct Online {
    pub id: DisplayId,
    /// CoreGraphics' display UUID, uppercase.
    pub uuid: String,
    /// The name macOS shows for it; empty when it has none.
    pub name: String,
    /// Global bounds in points.
    pub bounds: Rect,
    /// False while it sleeps: online but not active.
    pub active: bool,
    pub main: bool,
    pub builtin: bool,
    /// The display it mirrors, if it is a mirror secondary.
    pub mirror_of: Option<DisplayId>,
    pub class: Class,
}

/// A user display. Only this module builds one, so a later write path that
/// takes it can't reach a hidden display.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct UserDisplay(DisplayId);

impl UserDisplay {
    pub fn id(self) -> DisplayId {
        self.0
    }
}

/// One tile of the Displays window: a user display, or a mirror set.
#[derive(Clone, Debug, PartialEq)]
pub struct Tile {
    pub display: UserDisplay,
    /// The members' names, the primary first.
    pub names: Vec<String>,
    pub bounds: Rect,
    pub main: bool,
    pub builtin: bool,
    pub active: bool,
}

/// Which display holds one outer edge of the displays' bounding box.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Holder {
    Display {
        id: DisplayId,
        class: Class,
    },
    /// Two displays share the extreme, a user display sleeps, or nothing
    /// is online.
    Ambiguous,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Inventory {
    pub displays: Vec<Online>,
}

impl Inventory {
    pub fn new(displays: Vec<Online>) -> Self {
        Self { displays }
    }

    pub fn get(&self, id: DisplayId) -> Option<&Online> {
        self.displays.iter().find(|d| d.id == id)
    }

    /// The online display with this CoreGraphics UUID, hidden ones included.
    pub fn by_uuid(&self, uuid: &str) -> Option<&Online> {
        self.displays
            .iter()
            .find(|d| !d.uuid.is_empty() && d.uuid.eq_ignore_ascii_case(uuid))
    }

    /// How many displays of each class are online.
    pub fn count(&self, class: Class) -> usize {
        self.displays.iter().filter(|d| d.class == class).count()
    }

    /// How many displays the window doesn't draw because they are hidden:
    /// Agent Displays of every instance and the closet.
    pub fn hidden_count(&self) -> usize {
        self.displays.iter().filter(|d| d.class.hidden()).count()
    }

    /// Agent Displays of every instance, fillers included.
    pub fn agent_count(&self) -> usize {
        self.count(Class::Ours) + self.count(Class::OtherInstance)
    }

    /// What the canvas draws: the user's displays, each mirror set as one
    /// tile named after its members. Main display first, then left to right.
    pub fn ui_tiles(&self) -> Vec<Tile> {
        let mut tiles: Vec<Tile> = self
            .displays
            .iter()
            .filter(|d| d.class == Class::User)
            .map(|d| {
                let mut names = vec![d.name.clone()];
                names.extend(
                    self.displays
                        .iter()
                        .filter(|m| m.class == Class::MirrorSecondary && m.mirror_of == Some(d.id))
                        .map(|m| m.name.clone()),
                );
                Tile {
                    display: UserDisplay(d.id),
                    names,
                    bounds: d.bounds,
                    main: d.main,
                    builtin: d.builtin,
                    active: d.active,
                }
            })
            .collect();
        tiles.sort_by(|a, b| {
            b.main
                .cmp(&a.main)
                .then(a.bounds.x.total_cmp(&b.bounds.x))
                .then(a.bounds.y.total_cmp(&b.bounds.y))
        });
        tiles
    }

    /// The displays Universal Control enumerates: every online display but
    /// a mirror secondary, hidden ones included.
    pub fn uc_set(&self) -> Vec<&Online> {
        self.displays
            .iter()
            .filter(|d| d.mirror_of.is_none())
            .collect()
    }

    /// Which display of `uc_set` holds the left or right extreme of the
    /// bounding box: where Universal Control attaches a Mac with no
    /// stored link.
    pub fn edge_holder(&self, side: Side) -> Holder {
        let set = self.uc_set();
        if set.is_empty() || set.iter().any(|d| d.class == Class::User && !d.active) {
            return Holder::Ambiguous;
        }
        let edge = |d: &Online| match side {
            Side::Left => -d.bounds.x,
            Side::Right => d.bounds.max_x(),
        };
        let extreme = set.iter().map(|d| edge(d)).fold(f64::MIN, f64::max);
        #[expect(
            clippy::float_cmp,
            reason = "exact comparison is the rule: an epsilon misses real changes of small values"
        )]
        let mut at = set.iter().filter(|d| edge(d) == extreme);
        match (at.next(), at.next()) {
            (Some(d), None) => Holder::Display {
                id: d.id,
                class: d.class,
            },
            _ => Holder::Ambiguous,
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn display(id: DisplayId, class: Class, x: f64, y: f64, w: f64, h: f64) -> Online {
        Online {
            id,
            uuid: format!("00000000-0000-0000-0000-{id:012X}"),
            name: format!("Display {id}"),
            bounds: Rect::new(x, y, w, h),
            active: true,
            main: false,
            builtin: false,
            mirror_of: None,
            class,
        }
    }

    /// The developer's shape: built-in, closet bottom right, five of ours
    /// right of the built-in, another instance's display, and a mirror
    /// secondary of the built-in.
    pub(crate) fn developer() -> Inventory {
        let mut builtin = display(1, Class::User, 0., 0., 1728., 1117.);
        builtin.main = true;
        builtin.builtin = true;
        builtin.name = "Built-in Retina Display".into();
        let mut displays = vec![builtin];
        for i in 0..5 {
            displays.push(display(
                10 + i,
                Class::Ours,
                1728. + 1280. * f64::from(i),
                -800.,
                1280.,
                800.,
            ));
        }
        displays.push(display(
            20,
            Class::OtherInstance,
            1728.,
            -1600.,
            1280.,
            800.,
        ));
        displays.push(display(30, Class::Closet, 1728., 1117., 1920., 1080.));
        let mut mirror = display(40, Class::MirrorSecondary, 0., 0., 1728., 1117.);
        mirror.mirror_of = Some(1);
        mirror.name = "Projector".into();
        displays.push(mirror);
        Inventory::new(displays)
    }

    #[test]
    fn a_vendor_match_alone_does_not_hide_another_product() {
        for (vendor, model) in [(0x5353, 999), (0x4145, 2)] {
            assert_eq!(classify(vendor, model, false, None), Class::User);
            assert_eq!(
                classify(vendor, model, false, Some(7)),
                Class::MirrorSecondary
            );
            assert_eq!(
                DisplayRole::from_hardware(vendor, model, false),
                DisplayRole::User
            );
        }
    }

    #[test]
    fn hidden_displays_stay_hidden_during_mirroring_and_staging() {
        for model in [0, 1] {
            assert_eq!(
                classify(0x5353, model, false, Some(7)),
                Class::OtherInstance
            );
            assert_eq!(
                DisplayRole::from_hardware(0x5353, model, false),
                DisplayRole::Agent
            );
            assert_eq!(
                DisplayRole::from_hardware(0x5353, model, true),
                DisplayRole::User
            );
        }
        assert_eq!(classify(0x4145, 1, false, Some(7)), Class::Closet);
        assert_eq!(
            DisplayRole::from_hardware(0x4145, 1, true),
            DisplayRole::Closet
        );
    }

    #[test]
    fn classify_puts_ours_first_then_hardware_then_mirrors() {
        assert_eq!(classify(AGENT_VENDOR, 0, true, None), Class::Ours);
        assert_eq!(classify(AGENT_VENDOR, 0, false, None), Class::OtherInstance);
        assert_eq!(classify(CLOSET_VENDOR, 1, false, None), Class::Closet);
        assert_eq!(classify(CLOSET_VENDOR, 2, false, None), Class::User);
        assert_eq!(classify(0x610, 7, false, Some(1)), Class::MirrorSecondary);
        assert_eq!(classify(0x610, 7, false, None), Class::User);
    }

    #[test]
    fn ui_tiles_hide_every_hidden_display_and_collapse_mirrors() {
        let inv = developer();
        let tiles = inv.ui_tiles();
        assert_eq!(tiles.len(), 1);
        assert_eq!(tiles[0].display.id(), 1);
        assert_eq!(tiles[0].names, ["Built-in Retina Display", "Projector"]);
        assert!(tiles[0].main);
        assert_eq!(inv.hidden_count(), 7);
        assert_eq!(inv.agent_count(), 6);
    }

    #[test]
    fn uc_set_drops_only_the_mirror_secondary() {
        let inv = developer();
        let ids: Vec<_> = inv.uc_set().iter().map(|d| d.id).collect();
        assert_eq!(ids, [1, 10, 11, 12, 13, 14, 20, 30]);
    }

    #[test]
    fn edge_holder_names_the_display_at_each_extreme() {
        let inv = developer();
        assert_eq!(
            inv.edge_holder(Side::Left),
            Holder::Display {
                id: 1,
                class: Class::User
            }
        );
        // Ours ends at 1728 + 5 * 1280 = 8128; the closet at 3648.
        assert_eq!(
            inv.edge_holder(Side::Right),
            Holder::Display {
                id: 14,
                class: Class::Ours
            }
        );
    }

    #[test]
    fn equal_extremes_an_asleep_user_display_or_nothing_is_ambiguous() {
        let mut inv = Inventory::new(vec![
            display(1, Class::User, 0., 0., 1000., 800.),
            display(2, Class::Closet, 0., 800., 1000., 800.),
        ]);
        assert_eq!(inv.edge_holder(Side::Left), Holder::Ambiguous);
        assert_eq!(inv.edge_holder(Side::Right), Holder::Ambiguous);
        inv.displays[1].bounds.x = 1000.;
        assert_eq!(
            inv.edge_holder(Side::Right),
            Holder::Display {
                id: 2,
                class: Class::Closet
            }
        );
        inv.displays[0].active = false;
        assert_eq!(inv.edge_holder(Side::Right), Holder::Ambiguous);
        assert_eq!(
            Inventory::default().edge_holder(Side::Left),
            Holder::Ambiguous
        );
    }

    #[test]
    fn by_uuid_finds_hidden_displays_in_any_case() {
        let inv = developer();
        let closet = inv.by_uuid("00000000-0000-0000-0000-00000000001e").unwrap();
        assert_eq!(closet.class, Class::Closet);
        assert!(inv.by_uuid("").is_none());
    }
}
