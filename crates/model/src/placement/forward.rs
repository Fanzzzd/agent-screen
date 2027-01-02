//! How a window comes in front of the others on its display, and which of
//! them a press in it may reach.

use crate::model::Rect;
#[cfg(not(test))]
use crate::prelude::*;

/// A normal window on an Agent Display.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stacked {
    pub window: u32,
    /// The app it belongs to; for a file panel, the one that asked for it.
    pub pid: i32,
    pub bounds: Rect,
    /// A window of macOS itself, which is for the user to see.
    pub system: bool,
    /// Another process draws its content, as a file panel's.
    pub hosted: bool,
}

/// What an app says one of its windows is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Described {
    /// An ordinary window the user can work beside.
    Document,
    /// A dialog, panel or pop-up.
    Other,
    /// The app answered without it, or without saying what it is.
    Nothing,
    /// The app didn't answer in full.
    Unread,
}

/// What to do so that nothing but its own dialogs and panels covers a window
/// on the display (`bring_forward`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Forward {
    /// Nothing covers it, or it isn't on the display.
    Clear,
    /// Something covers it that stays where it is.
    Stuck,
    /// Raise these, in this order: it, then the windows of its app that stay
    /// above it.
    Raise(Vec<u32>),
}

/// The windows of `pid` above `window` that may go behind it: another
/// document, with the sheets and panels attached to that one. A dialog that
/// stands alone isn't among them, as it may be about `window`. `root` is the
/// window at the top of what one is attached to, itself if it stands alone;
/// `document` tells a document from a dialog, and is asked once for each.
/// Neither is asked while none of the app's windows covers `window`.
pub fn apart(
    order: &[Stacked],
    window: u32,
    pid: i32,
    root: impl Fn(u32) -> Option<u32>,
    mut document: impl FnMut(u32) -> bool,
) -> Vec<u32> {
    let own: Vec<&Stacked> = order.iter().filter(|w| w.pid == pid).collect();
    let Some(at) = own.iter().position(|w| w.window == window) else {
        return Vec::new();
    };
    let (above, target) = (&own[..at], own[at]);
    if !above.iter().any(|w| w.bounds.intersects(&target.bounds)) {
        return Vec::new();
    }
    let Some(home) = root(window) else {
        return Vec::new();
    };
    let hosted = |id| own.iter().any(|w| w.window == id && w.hosted);
    let mut known: Vec<(u32, bool)> = Vec::new();
    let mut goes_behind = |id| {
        let Some(top) = root(id).filter(|&top| top != home) else {
            return false;
        };
        if let Some(&(_, answer)) = known.iter().find(|(asked, _)| *asked == top) {
            return answer;
        }
        let answer = !hosted(top) && document(top);
        known.push((top, answer));
        answer
    };
    above
        .iter()
        .map(|w| w.window)
        .filter(|&id| goes_behind(id))
        .collect()
}

/// Whether a press that lands in `hit`, a window of the same app, misses the
/// `window` its action names: `hit` is another document, or is attached to
/// one. A window that wasn't read counts, and so does one the app says
/// nothing about, as the action can name it, unless that one `floats` above
/// the normal ones, as a list the app draws under a field does. A file panel
/// that stands alone doesn't count.
pub fn misses(
    hit: &Stacked,
    floats: bool,
    window: u32,
    root: impl Fn(u32) -> u32,
    described: impl FnOnce(u32) -> Described,
) -> bool {
    let top = root(hit.window);
    hit.window != window
        && top != root(window)
        && !(hit.hosted && top == hit.window)
        && match described(top) {
            Described::Document | Described::Unread => true,
            Described::Other => false,
            Described::Nothing => !floats,
        }
}

/// How `window` of `pid` comes in front of the other apps' windows, and of
/// its app's in `apart`, that cover it. `order` is front to back. Nothing
/// goes above a window of the user's front app or of macOS itself, and no
/// window of the user's front app is raised, nor any while that app can't be
/// read.
pub fn bring_forward(
    order: &[Stacked],
    window: u32,
    pid: i32,
    apart: &[u32],
    user_front: Option<i32>,
) -> Forward {
    let Some(at) = order
        .iter()
        .position(|w| w.window == window && w.pid == pid)
    else {
        return Forward::Clear;
    };
    let (above, target) = (&order[..at], order[at]);
    let stays_above = |w: &&Stacked| w.pid == pid && !apart.contains(&w.window);
    let others = || above.iter().filter(|w| !stays_above(w));
    if !others().any(|w| w.bounds.intersects(&target.bounds)) {
        return Forward::Clear;
    }
    let Some(user_front) = user_front.filter(|&front| front != pid) else {
        return Forward::Stuck;
    };
    let raised: Vec<&Stacked> = core::iter::once(&target)
        .chain(above.iter().rev().filter(stays_above))
        .collect();
    let stays = |w: &&Stacked| w.system || w.pid == user_front;
    if others()
        .filter(stays)
        .any(|w| raised.iter().any(|r| r.bounds.intersects(&w.bounds)))
    {
        return Forward::Stuck;
    }
    Forward::Raise(raised.iter().map(|w| w.window).collect())
}
