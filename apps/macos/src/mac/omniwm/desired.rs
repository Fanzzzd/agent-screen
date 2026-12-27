//! What Agent Screen claims, the file each claim goes in, and the claim a wait
//! looks for in an acknowledgement.

use agent_screen_model::omniwm_claims::{
    Acknowledgement, DisplayClaim, DisplayReservation, WindowClaim, WindowOwnerReservation,
};
use std::collections::BTreeSet;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Desired {
    pub(super) reservations: Vec<DisplayReservation>,
    pub(super) displays: Vec<DisplayClaim>,
    pub(super) windows: Vec<WindowClaim>,
    pub(super) window_owner_reservations: Vec<WindowOwnerReservation>,
}

/// One claim file, with its own producer id and generations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Part {
    /// Displays and the reservations made before they exist.
    Displays,
    /// Windows and the owner reservations they replace. These two stay in one
    /// file, so no acknowledgement falls between dropping one and adding the other.
    Windows,
    /// Every claimed window. Nothing waits for this one, so a window that
    /// `Windows` leaves out stays claimed and holds up no other. `OmniWM` reads
    /// the files one by one, so a window that moved between two of them could be
    /// missing from both.
    Held,
}

impl Desired {
    /// What `part` names. `Windows` leaves out those in `aside`, and `Held`
    /// those in `refused`.
    pub(super) fn part(&self, part: Part, aside: &BTreeSet<u32>, refused: &BTreeSet<u32>) -> Self {
        let without = |left_out: &BTreeSet<u32>| {
            let windows = self.windows.iter();
            windows
                .filter(|w| !left_out.contains(&w.id))
                .cloned()
                .collect()
        };
        match part {
            Part::Displays => Self {
                reservations: self.reservations.clone(),
                displays: self.displays.clone(),
                ..Self::default()
            },
            Part::Windows => Self {
                windows: without(aside),
                window_owner_reservations: self.window_owner_reservations.clone(),
                ..Self::default()
            },
            Part::Held => Self {
                windows: without(refused),
                ..Self::default()
            },
        }
    }

    pub(super) fn holds(&self, claim: Claim<'_>) -> bool {
        match claim {
            Claim::Window(id) => self.windows.iter().any(|w| w.id == id),
            Claim::WindowOwner(token) => self
                .window_owner_reservations
                .iter()
                .any(|r| r.token == token),
            Claim::Reservation(token) => self.reservations.iter().any(|r| r.token == token),
            Claim::Display(id, token) => {
                self.displays.iter().any(|d| d.id == id)
                    && self.reservations.iter().any(|r| r.token == token)
            }
        }
    }
}

/// The one claim a wait needs `OmniWM` to acknowledge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Claim<'a> {
    Window(u32),
    WindowOwner(&'a str),
    Reservation(&'a str),
    /// A display, with the reservation it was made under.
    Display(u32, &'a str),
}

impl std::fmt::Display for Claim<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Window(id) => write!(f, "claim for window {id}"),
            Self::WindowOwner(token) => write!(f, "window owner reservation {token}"),
            Self::Reservation(token) => write!(f, "display reservation {token}"),
            Self::Display(id, _) => write!(f, "claim for display {id}"),
        }
    }
}

impl Claim<'_> {
    pub(super) fn part(self) -> Part {
        match self {
            Self::Window(_) | Self::WindowOwner(_) => Part::Windows,
            Self::Reservation(_) | Self::Display(..) => Part::Displays,
        }
    }

    /// Why `ack` leaves this claim out.
    pub(super) fn skip(self, ack: &Acknowledgement) -> Option<&str> {
        match self {
            Self::Window(id) => ack.window_skip(id),
            Self::WindowOwner(token) | Self::Reservation(token) => ack.reservation_skip(token),
            Self::Display(id, token) => {
                ack.display_skip(id).or_else(|| ack.reservation_skip(token))
            }
        }
    }
}
