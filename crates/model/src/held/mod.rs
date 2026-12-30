//! A window another Agent Session holds, and how one session gets it only
//! on the user's word (ADR 0017).
//!
//! A window is held when it sits on another session's live Agent Display or
//! on a Review Display, or when another session's display records it, or
//! started its app, while it sits on the user's screen. `place_window` for
//! such a window opens a Window Request that names the holder
//! ([`Held`]); Hand Over moves the window with [`Displays::transfer`]. A
//! user's instruction relayed in the conversation moves it without the card
//! only when it names the window or its app ([`names_window`]). A Window
//! Authorization never does. A window another live session has moves by
//! Window Turn instead, with no card (ADR 0030, `window_turn`); the card
//! stays for a Review Display's window and a Protected App.

use crate::model::{Display, DisplayId, Displays, Origin, Record, WindowTarget};
#[cfg(not(test))]
use crate::prelude::*;

/// Who holds a window another session asks for, as the Window Request
/// names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Held {
    /// The display that holds it: the one it sits on, or the one that
    /// records it while it sits on the user's screen.
    pub display: DisplayId,
    /// That display's Display Label: "Claude Code · Book flights".
    pub label: String,
    /// Its client's name, for the card's Keep: "Claude Code".
    pub agent: String,
    /// Where the window is, so the card says it as it is.
    pub place: Place,
    /// Holder session key, idle / call-in-flight / disconnected duration, and
    /// connection state for agent error diagnostics (#189).
    pub status: Option<crate::session::HolderStatus>,
}

/// Where a held window is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// On the holder's live Agent Display.
    Display,
    /// On a Review Display: its session stopped using it.
    Review,
    /// On the user's screen, while the holder's display records it or
    /// started its app.
    UserScreen,
}

/// What `Displays::transfer` changed, for `undo_transfer` when the window
/// doesn't arrive.
#[derive(Clone, Debug, PartialEq)]
pub struct Transfer {
    pub from: DisplayId,
    /// Lifetime of `from` when the transfer began.
    pub from_lifetime: u64,
    pub to: DisplayId,
    /// Lifetime of `to` when the transfer began.
    to_lifetime: u64,
    pub target: WindowTarget,
    /// The record `to` now has: a Handover from the user stays one, with
    /// its return location.
    pub record: Record,
    /// The records the holder's side had, by `(display, lifetime)`.
    removed: Vec<(DisplayId, u64, Record)>,
    /// Whether each display marked as given away had it so before, by `(display, lifetime)`.
    given_before: Vec<(DisplayId, u64, bool)>,
    /// `to`'s record of the window before, if it had one.
    before_to: Option<Record>,
    /// `from` had `target` marked returned when reclaiming a window still
    /// physically stranded on an ended Review Display (#414).
    from_returned_removed: bool,
    /// Original record removed from `from.returned_records` during stranded
    /// Review Display recovery, restored if the transfer is undone (#414).
    from_returned_record: Option<Record>,
    /// `to` had the window as one the user took back.
    was_returned: bool,
    /// The mark that keeps a second move of the window out until this one
    /// finishes or is undone.
    serial: u64,
    /// Record serial assigned on `to` when this transfer started, so stale
    /// rollback never overwrites a newer placement or Hand Over (#413).
    to_serial: u64,
    /// Turn-slot move token owned by this transfer so stale cleanup never
    /// clears a newer turn's `moving` flag after Take Back.
    pub move_token: Option<u64>,
}

impl Transfer {
    /// The handover marker serial installed on `to` for this transfer.
    pub fn serial(&self) -> u64 {
        self.serial
    }

    /// The record serial assigned on `to` when this transfer started (#413).
    pub fn to_serial(&self) -> u64 {
        self.to_serial
    }
}

/// Whether the user's words, as the agent relayed them, name the app: one
/// of `names` (the app's name, its owner name, its bundle id), ignoring
/// case. Only then does a conversation instruction move a window another
/// session holds without the card; anything vaguer opens the card. A name
/// counts only as whole words in the same order: "check my email" doesn't
/// name Mail, nor "search" Arc. A name written in Chinese or Japanese,
/// which put no spaces between words, counts where it appears. Window
/// titles don't count: "open a new tab" would name a window titled New Tab.
/// Names shorter than two characters count for nothing.
pub fn names_window(words: &str, names: &[&str]) -> bool {
    let words = words.to_lowercase();
    let spoken = tokens(&words);
    names.iter().any(|name| {
        let name = name.trim().to_lowercase();
        if name.chars().filter(|c| c.is_alphanumeric()).count() < 2 {
            return false;
        }
        if name.chars().any(unspaced) {
            return words.contains(&name);
        }
        let wanted = tokens(&name);
        !wanted.is_empty()
            && spoken
                .windows(wanted.len())
                .any(|run| run == wanted.as_slice())
    })
}

/// The words of a text: its runs of letters and digits.
fn tokens(text: &str) -> Vec<&str> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .collect()
}

/// A character of a script written without spaces between words.
fn unspaced(c: char) -> bool {
    matches!(c as u32,
        0x3040..=0x30FF // kana
        | 0x3400..=0x4DBF // CJK extension A
        | 0x4E00..=0x9FFF // CJK unified ideographs
        | 0xF900..=0xFAFF) // CJK compatibility ideographs
}

impl<H> Display<H> {
    /// Whether this display holds `target` against another session: its
    /// record, or a window of an app it started that the user didn't make
    /// or take back, and that the user hasn't given to another session.
    pub fn holds(&self, target: WindowTarget) -> bool {
        !self.given.contains(&target.window_id)
            && (self.records.contains_key(&target.window_id)
                || (self.started.contains(&target.pid)
                    && !self.user_made.contains(&target.window_id)
                    && !self.returned.contains(&target.window_id)))
    }
}

impl<H> Displays<H> {
    /// Who holds `target` against the session of display `asking`. `on` is
    /// the Agent Display the window sits on, if any. It is held by that
    /// display when another live session uses it, or when it is a Review
    /// Display, the asker's own included. A window on the user's screen is
    /// held by a display of another session that records it or started its
    /// app. None for the asker's own live displays, for a display no
    /// session uses, and for the user's windows.
    pub fn held_by(
        &self,
        asking: DisplayId,
        target: WindowTarget,
        on: Option<DisplayId>,
    ) -> Option<Held> {
        self.held_by_inner(asking, target, on, None)
    }

    /// Same as [`Displays::held_by`], populating [`Held::status`] with the
    /// holder's session key, idle / in-flight / disconnected time, and
    /// connection state at monotonic `now_ms` (#189).
    pub fn held_by_at(
        &self,
        asking: DisplayId,
        target: WindowTarget,
        on: Option<DisplayId>,
        now_ms: u64,
    ) -> Option<Held> {
        self.held_by_inner(asking, target, on, Some(now_ms))
    }

    /// Resolve which Agent Display owns `target` from `bounds` and `displays`
    /// through the single model rule (`effective_agent_display`) and then
    /// evaluate [`Displays::held_by_at`] (#204, M4).
    #[cfg(test)]
    fn held_by_bounds_at(
        &self,
        asking: DisplayId,
        target: WindowTarget,
        bounds: &crate::model::Rect,
        displays: &[(DisplayId, crate::model::Rect, bool)],
        now_ms: u64,
    ) -> Option<Held> {
        let on = crate::arrangement::effective_agent_display(
            bounds,
            displays,
            self.recorded_display_of(target.window_id),
        )
        .map(|(id, _)| id);
        self.held_by_at(asking, target, on, now_ms)
    }

    fn held_by_inner(
        &self,
        asking: DisplayId,
        target: WindowTarget,
        on: Option<DisplayId>,
        now_ms: Option<u64>,
    ) -> Option<Held> {
        let asker = self.get(asking).filter(|d| d.is_live())?;
        let held = |d: &Display<H>, place: Place| Held {
            display: d.id,
            label: d.label(),
            agent: d.agent_name().to_string(),
            place,
            status: now_ms.and_then(|now| self.holder_status_at(d.id, now)),
        };
        if let Some(on) = on {
            let d = self.get(on)?;
            let theirs = d.owner.is_some()
                && d.id != asker.id
                && (d.is_ended() || !self.same_session(asking, on));
            let place = if d.is_ended() {
                Place::Review
            } else {
                Place::Display
            };
            return theirs.then(|| held(d, place));
        }
        // On the user's screen, only a session still at work holds it: a
        // Review Display's records keep nothing off its own screen.
        self.list
            .iter()
            .filter(|d| d.is_live() && !self.same_session(asking, d.id))
            .find(|d| d.holds(target))
            .map(|d| held(d, Place::UserScreen))
    }

    /// Move window `target` of app `app` from display `from`, which holds
    /// it for another session, to live display `to`, on the user's word: a
    /// Placement. The holder's side drops its record and marks the window
    /// given away, so its session hears it. The record `to` gets is a
    /// Placement, or a Handover with the same return location when the user
    /// had handed the window over to the holder: it still goes back to the
    /// user, not to the holder, when `to` stops being used. The user's word
    /// for this window brings it back under `to`'s Window Authorization.
    pub fn transfer(
        &mut self,
        from: DisplayId,
        to: DisplayId,
        target: WindowTarget,
    ) -> Result<Transfer, String> {
        self.transfer_inner(from, to, target, false)
    }

    /// The user gave `moved`'s window to its new holder with their own Hand
    /// Over (`Record::proven`). Call it as the move starts. No other move
    /// between sessions proves anything: a turn is taken with no word from
    /// the user, and words an agent relays may name only the app.
    pub fn prove_given(&mut self, moved: &mut Transfer) {
        let window = moved.target.window_id;
        if let Some(d) = self.get_mut(moved.to)
            && d.record_serial(window) == Some(moved.to_serial)
            && let Some(record) = d.records.get_mut(&window)
        {
            record.proven = true;
            moved.record.proven = true;
        }
    }

    /// Like [`Displays::transfer`], but when `from` is an ended Review Display
    /// and the caller confirmed `target` is still physically sitting on `from`
    /// (for example after an earlier return attempt failed), reclaim it even
    /// if `from`'s records no longer mark it held (#414).
    pub fn transfer_stranded_on_review(
        &mut self,
        from: DisplayId,
        to: DisplayId,
        target: WindowTarget,
    ) -> Result<Transfer, String> {
        self.transfer_inner(from, to, target, true)
    }

    fn retake_given(
        &mut self,
        to: DisplayId,
        asker: Option<&String>,
        window: u32,
        given_before: &mut Vec<(DisplayId, u64, bool)>,
    ) {
        let mine: Vec<DisplayId> = self
            .list
            .iter()
            .filter(|d| {
                d.id == to || (asker.is_some() && d.owner.as_ref().map(|o| &o.session_key) == asker)
            })
            .map(|d| d.id)
            .collect();
        for id in mine {
            if let Some(d) = self.get_mut(id) {
                let lt = d.lifetime;
                if d.given.remove(&window) {
                    given_before.push((id, lt, true));
                }
            }
        }
    }

    fn check_transfer(
        &self,
        from: DisplayId,
        to: DisplayId,
        target: WindowTarget,
        allow_stranded_review: bool,
    ) -> Result<bool, String> {
        let window = target.window_id;
        if from == to || self.same_session(from, to) {
            return Err(format!("display {from} is one of this session's own"));
        }
        if !self.get(to).is_some_and(Display::is_live) {
            return Err("the display has ended".into());
        }
        let Some(holder) = self.get(from) else {
            return Err(
                "the display that had the window closed while the user decided. Call place_window again"
                    .into(),
            );
        };
        let stranded_review = allow_stranded_review && holder.is_ended();
        let holder_was_returned = holder.returned.contains(&window);
        // The user took it back from `from`, it went to another session
        // meanwhile, or `from` let it go or is a new display with a reused
        // id: `from` has nothing to give unless the caller verified it is still
        // physically stranded on an ended Review Display.
        if !stranded_review && (holder_was_returned || !holder.holds(target)) {
            return Err(format!(
                "display {from} no longer has the window. Call place_window again"
            ));
        }
        // Stranded review recovery must never bypass another live session's
        // Window Turn if a different live display currently holds the window.
        if stranded_review
            && self
                .list
                .iter()
                .any(|d| d.id != from && d.id != to && d.is_live() && d.holds(target))
        {
            return Err(format!(
                "display {from} no longer has the window. Call place_window again"
            ));
        }
        if self
            .list
            .iter()
            .any(|d| d.handing_over.contains_key(&window))
        {
            return Err(
                "the window is being handed over right now; wait for that placement to finish"
                    .into(),
            );
        }
        Ok(stranded_review)
    }

    fn transfer_inner(
        &mut self,
        from: DisplayId,
        to: DisplayId,
        target: WindowTarget,
        allow_stranded_review: bool,
    ) -> Result<Transfer, String> {
        let window = target.window_id;
        let stranded_review = self.check_transfer(from, to, target, allow_stranded_review)?;
        // Every display outside the asker's session that records it lets
        // it go: normally only `from`. Stranded review recovery only strips
        // non-live displays so it never clears a live display's record.
        let mut removed = Vec::new();
        let mut given_before = Vec::new();
        let ids: Vec<DisplayId> = self
            .list
            .iter()
            .filter(|d| {
                d.id != to
                    && !self.same_session(d.id, to)
                    && (!stranded_review || !d.is_live() || d.id == from)
                    && (d.id == from || d.records.contains_key(&window))
            })
            .map(|d| d.id)
            .collect();
        // The holder's session started its app on one display and may
        // have moved it to another (ADR 0016): every display of that
        // session marks it, so none takes it back as its own. Only the
        // displays that had it tell their session.
        let asker = self
            .get(to)
            .and_then(|d| d.owner.as_ref())
            .map(|o| o.session_key.clone());
        let keys: Vec<String> = ids
            .iter()
            .filter_map(|&id| self.get(id)?.owner.as_ref())
            .map(|o| o.session_key.clone())
            .filter(|k| Some(k) != asker.as_ref())
            .collect();
        let quiet: Vec<DisplayId> = self
            .list
            .iter()
            .filter(|d| !ids.contains(&d.id) && d.id != to)
            .filter(|d| {
                d.owner
                    .as_ref()
                    .is_some_and(|o| keys.contains(&o.session_key))
            })
            .map(|d| d.id)
            .collect();
        for id in ids.iter().copied().chain(quiet) {
            let Some(d) = self.get_mut(id) else { continue };
            let lt = d.lifetime;
            if let Some(record) = d.records.remove(&window) {
                d.bump_record_serial(window);
                removed.push((id, lt, record));
            }
            let fresh = d.given.insert(window);
            given_before.push((id, lt, !fresh));
        }
        let from_returned_record = if stranded_review {
            self.get_mut(from)
                .and_then(|d| d.returned_records.remove(&window))
        } else {
            None
        };
        let source_record = removed
            .iter()
            .find(|(id, _, _)| *id == from)
            .map(|(_, _, r)| r)
            .or(from_returned_record.as_ref())
            .or_else(|| removed.first().map(|(_, _, r)| r));
        let handover = source_record.filter(|r| r.origin == Origin::HandedOver);
        let record = Record {
            target,
            origin: if handover.is_some() {
                Origin::HandedOver
            } else {
                Origin::Placed
            },
            disposition: None,
            home: handover.and_then(|r| r.home.clone()),
            left: false,
            pending_recovery: false,
            proven: false,
        };
        // The asker's session has the window now: none of its displays
        // counts it as given away any more, so they hold it again.
        self.retake_given(to, asker.as_ref(), window, &mut given_before);
        let from_returned_removed = if stranded_review {
            self.get_mut(from)
                .is_some_and(|d| d.returned.remove(&window))
        } else {
            false
        };
        let from_lifetime = self.get(from).map_or(0, |d| d.lifetime);
        let d = self.get_mut(to).expect("checked live");
        let to_lifetime = d.lifetime;
        let before_to = d.records.insert(window, record.clone());
        let to_serial = d.bump_record_serial(window);
        let was_returned = d.returned.remove(&window);
        d.handover_serial += 1;
        let serial = d.handover_serial;
        d.handing_over.insert(window, serial);
        if let Some(access) = self.access_mut(to) {
            access.excluded.remove(&window);
        }
        self.publish_recorded_owners();
        Ok(Transfer {
            from,
            from_lifetime,
            to,
            to_lifetime,
            target,
            record,
            removed,
            given_before,
            before_to,
            from_returned_removed,
            from_returned_record,
            was_returned,
            serial,
            to_serial,
            move_token: None,
        })
    }

    /// The window is on display `to`: a later move of it may go ahead.
    pub fn finish_transfer(&mut self, transfer: &Transfer) {
        let window = transfer.target.window_id;
        if let Some(d) = self.get_mut(transfer.to)
            && d.lifetime == transfer.to_lifetime
            && d.handing_over.get(&window) == Some(&transfer.serial)
        {
            d.handing_over.remove(&window);
            self.publish_recorded_owners();
        }
    }

    /// The window didn't reach display `to`: put the records back, unless
    /// the user took the window back, the display was replaced (lifetime
    /// changed), or it was placed again since. A regather may have marked
    /// the record as left on its own meanwhile (`mark_left_on`): that is
    /// still the transfer's record, and the mark is kept.
    pub fn undo_transfer(&mut self, transfer: Transfer) {
        let window = transfer.target.window_id;
        self.finish_transfer(&transfer);
        let owned_elsewhere = self.list.iter().any(|d| {
            d.id != transfer.to
                && (d.records.contains_key(&window) || d.handing_over.contains_key(&window))
        });
        let replaced_on_to = self.get(transfer.to).is_some_and(|d| {
            d.lifetime == transfer.to_lifetime
                && (d.handing_over.contains_key(&window)
                    || d.given.contains(&window)
                    || (d.records.contains_key(&window)
                        && d.record_serial(window) != Some(transfer.to_serial)))
        });
        if owned_elsewhere || replaced_on_to {
            self.publish_recorded_owners();
            return;
        }
        let to_returned = self
            .get(transfer.to)
            .is_some_and(|d| d.lifetime == transfer.to_lifetime && d.returned.contains(&window));
        if to_returned {
            if self.get(transfer.from).is_some_and(|d| {
                d.lifetime == transfer.from_lifetime
                    && !d.records.contains_key(&window)
                    && !d.handing_over.contains_key(&window)
            }) {
                let _ = self.give_back(transfer.from, transfer.target);
            }
            self.publish_recorded_owners();
            return;
        }
        let to_still_ours = self.get(transfer.to).is_none_or(|d| {
            d.lifetime != transfer.to_lifetime
                || (d.records.contains_key(&window)
                    && d.record_serial(window) == Some(transfer.to_serial))
        });
        if !to_still_ours {
            self.publish_recorded_owners();
            return;
        }
        if let Some(d) = self.get_mut(transfer.to)
            && d.lifetime == transfer.to_lifetime
            && let Some(left) = d
                .records
                .get(&window)
                .filter(|r| {
                    Record {
                        left: transfer.record.left,
                        ..(*r).clone()
                    } == transfer.record
                })
                .map(|r| r.left)
            && !d.returned.contains(&window)
        {
            match transfer.before_to {
                Some(mut record) => {
                    record.left |= left;
                    d.records.insert(window, record);
                    d.bump_record_serial(window);
                }
                None => d.forget(window),
            }
            if transfer.was_returned {
                d.returned.insert(window);
            }
        }
        for (id, saved_lt, before) in transfer.given_before {
            if let Some(d) = self.get_mut(id)
                && d.lifetime == saved_lt
            {
                if before {
                    d.given.insert(window);
                } else {
                    d.given.remove(&window);
                }
            }
        }
        for (id, saved_lt, record) in transfer.removed {
            if let Some(d) = self.get_mut(id)
                && d.lifetime == saved_lt
                && !d.records.contains_key(&window)
                && !d.returned.contains(&window)
            {
                d.records.insert(window, record);
                d.bump_record_serial(window);
            }
        }
        if transfer.from_returned_removed
            && let Some(d) = self.get_mut(transfer.from)
            && d.lifetime == transfer.from_lifetime
        {
            d.returned.insert(window);
            if let Some(record) = transfer.from_returned_record {
                d.returned_records.insert(window, record);
            }
        }
        self.publish_recorded_owners();
    }
}

/// What `place_window` says when the user keeps a window another session holds:
/// a Review Display's, or a Protected App's that a live session has
/// (ADR 0017, ADR 0030).
pub fn declined_message(app: &str, held: &Held) -> String {
    let label = &held.label;
    match held.place {
        Place::Review => format!(
            "the user kept the {app} window on {label}, a display waiting for their review; it stays there. Work without it, or ask the user"
        ),
        Place::Display | Place::UserScreen => format!(
            "the user kept the {app} window, a protected app, with {label}; it stays there. Work without it, or ask again later"
        ),
    }
}

/// What `place_window` says when a Window Request for a held window times out.
pub fn timed_out_message(app: &str, seconds: f64, held: Option<&Held>) -> String {
    let whose = match held {
        Some(h) if h.place == Place::Review => {
            format!(" on {} [waiting for their review]", h.label)
        }
        Some(h) => format!(", a protected app, held by {}", h.label),
        None => String::new(),
    };
    format!(
        "the user didn't answer your request for the {app} window{whose} within {seconds:.0} s, so it's withdrawn. Ask again when they're around, or work without it"
    )
}

/// Timeout reply annotated with the Autonomy Mode, the rule that required
/// approval (`asks_because`), and where the card was shown (#414).
pub fn timed_out_message_with(
    app: &str,
    seconds: f64,
    held: Option<&Held>,
    mode: crate::autonomy::Mode,
    reason: Option<crate::autonomy::AskReason>,
) -> String {
    let mut msg = timed_out_message(app, seconds, held);
    if let Some(reason) = reason {
        msg = format!(
            "{msg} (autonomy_mode: {}, asks_because: {}; approval card shown under the Agent Screen menu bar icon)",
            mode.as_str(),
            reason.as_str()
        );
    }
    msg
}

/// Where a requested window sits when the user answers Hand Over, resolved
/// before moving it (`after_hand_over`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NowState<W> {
    Here,
    Held(Held),
    Users(W),
    Unheld,
    Gone,
}

/// Action taken after the user answers Hand Over on a Window Request card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HandOverAction<W> {
    AlreadyHere,
    Transfer(Held),
    AskAgain(Held),
    FromUser(W),
    MovedUnheld,
    Closed,
}

/// Pure decision function for `after_hand_over` (`control/agent.rs`): transfers
/// only when the holder named on the approved card still holds the window, and
/// asks again (`AskAgain`) if another session took the window meanwhile.
pub fn decide_after_hand_over<W>(
    where_now: NowState<W>,
    named_holder: Option<&Held>,
) -> HandOverAction<W> {
    match where_now {
        NowState::Here => HandOverAction::AlreadyHere,
        NowState::Held(now) if named_holder.is_some_and(|n| n.display == now.display) => {
            HandOverAction::Transfer(now)
        }
        NowState::Held(now) => HandOverAction::AskAgain(now),
        NowState::Users(window) => HandOverAction::FromUser(window),
        NowState::Unheld => HandOverAction::MovedUnheld,
        NowState::Gone => HandOverAction::Closed,
    }
}

/// Refusal message when an agent's pointer input on `click_display` lands on a
/// topmost visible window recorded on `owner_display` (M2).
pub fn foreign_top_window_message(
    click_display: DisplayId,
    owner_display: DisplayId,
    holder_label: Option<&str>,
) -> String {
    match holder_label {
        Some(label) => format!(
            "the topmost window under that point belongs to {label} on display {owner_display}, not display {click_display}; no input was sent so it cannot operate that window or click through to a hidden window below"
        ),
        None => format!(
            "the topmost window under that point is recorded on display {owner_display}, not display {click_display}; no input was sent so it cannot operate that window or click through to a hidden window below"
        ),
    }
}

#[cfg(test)]
mod tests;
