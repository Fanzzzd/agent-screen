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

    fn transfer_inner(
        &mut self,
        from: DisplayId,
        to: DisplayId,
        target: WindowTarget,
        allow_stranded_review: bool,
    ) -> Result<Transfer, String> {
        let window = target.window_id;
        if from == to || self.same_session(from, to) {
            return Err(format!("display {from} is one of this session's own"));
        }
        if !self.get(to).is_some_and(|d| d.is_live()) {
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
        };
        // The asker's session has the window now: none of its displays
        // counts it as given away any more, so they hold it again.
        let mine: Vec<DisplayId> = self
            .list
            .iter()
            .filter(|d| {
                d.id == to
                    || (asker.is_some()
                        && d.owner.as_ref().map(|o| &o.session_key) == asker.as_ref())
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

/// What place_window says when the user keeps a window another session holds:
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

/// What place_window says when a Window Request for a held window times out.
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
        msg.push_str(&format!(
            " (autonomy_mode: {}, asks_because: {}; approval card shown under the Agent Screen menu bar icon)",
            mode.as_str(),
            reason.as_str()
        ));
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
mod tests {
    use super::*;
    use crate::access::{Authority, Refusal};
    use crate::model::{EndReason, Home, Owner, Rect, WindowId};
    use crate::request::{Answer, Kind, NamedWindow, Resolution};
    use crate::session::Liveness;

    fn owner(key: &str, client: &str, title: &str, connection: u64) -> Owner {
        Owner {
            session_key: key.into(),
            client: client.into(),
            title: title.into(),
            connection,
        }
    }

    /// Display 7 is Claude Code's, task B, holding the window; display 8
    /// is Codex's, task A, asking.
    fn two_sessions() -> Displays<()> {
        let mut d = Displays::default();
        d.add(
            7,
            "d7".into(),
            (800.0, 600.0),
            Some(owner("holder", "Claude Code", "task B", 1)),
            (),
        );
        d.add(
            8,
            "d8".into(),
            (800.0, 600.0),
            Some(owner("asker", "Codex", "task A", 2)),
            (),
        );
        d
    }

    fn wechat(window: WindowId) -> WindowTarget {
        WindowTarget {
            pid: 30,
            window_id: window,
        }
    }

    fn named(window: WindowId) -> NamedWindow {
        NamedWindow {
            target: wechat(window),
            app: "WeChat".into(),
            title: "Chats".into(),
        }
    }

    fn home() -> Home {
        Home {
            frame: Rect::new(10.0, 20.0, 900.0, 700.0),
            workspace: Some("2".into()),
            minimized: false,
            space: None,
        }
    }

    #[test]
    fn a_window_on_another_sessions_display_is_held_by_it() {
        let mut d = two_sessions();
        d.get_mut(7)
            .unwrap()
            .claim(wechat(1), Origin::Launched, None);
        let held = d.held_by(8, wechat(1), Some(7)).unwrap();
        assert_eq!(
            held,
            Held {
                display: 7,
                label: "Claude Code · task B".into(),
                agent: "Claude Code".into(),
                place: Place::Display,
                status: None,
            }
        );
        // Not on the asker's own display, nor on one no session uses.
        assert_eq!(d.held_by(8, wechat(1), Some(8)), None);
        d.add(9, "peek".into(), (800.0, 600.0), None, ());
        assert_eq!(d.held_by(8, wechat(1), Some(9)), None);
        // A stray it recorded, on the user's screen, is held too, and the
        // card says it is on the user's screen.
        let stray = d.held_by(8, wechat(1), None).unwrap();
        assert_eq!((stray.display, stray.place), (7, Place::UserScreen));
        // A Review Display holds what is on it, the asker's own too.
        d.end(7, EndReason::Finished);
        assert_eq!(
            d.held_by(8, wechat(1), Some(7)).unwrap().place,
            Place::Review
        );
    }

    #[test]
    fn a_review_displays_records_hold_nothing_on_the_users_screen() {
        let mut d = two_sessions();
        d.get_mut(7).unwrap().started.insert(30);
        d.get_mut(7)
            .unwrap()
            .claim(wechat(1), Origin::Launched, None);
        d.end(7, EndReason::Finished);
        // The window sits on the user's screen: it is theirs, not waiting
        // for review on display 7.
        assert_eq!(d.held_by(8, wechat(1), None), None);
        assert_eq!(d.held_by(8, wechat(2), None), None);
    }

    #[test]
    fn the_request_names_the_asker_the_window_and_the_holder() {
        let mut d = two_sessions();
        let held = d.held_by(8, wechat(1), Some(7)).unwrap();
        let (_, _rx) = d.request_window(8, named(1), Some(held.clone())).unwrap();
        let asker = d.get(8).unwrap();
        assert_eq!(asker.label(), "Codex · task A");
        assert_eq!(asker.requests.window(), Some(&named(1)));
        assert_eq!(asker.requests.window_held(), Some(&held));
    }

    #[test]
    fn hand_over_moves_it_and_both_sessions_hear() {
        let mut d = two_sessions();
        d.get_mut(7).unwrap().started.insert(30);
        d.get_mut(7)
            .unwrap()
            .claim(wechat(1), Origin::Launched, None);
        let held = d.held_by(8, wechat(1), Some(7)).unwrap();
        let (_, mut rx) = d.request_window(8, named(1), Some(held)).unwrap();
        // The user's Hand Over: the waiting place_window moves it, so the
        // model asks the platform for nothing here.
        assert_eq!(d.answer(8, Kind::Window, None, Answer::Give), Ok(vec![]));
        assert_eq!(
            rx.try_recv().unwrap(),
            Some(Resolution::HandedOver(named(1)))
        );
        let moved = d.transfer(7, 8, wechat(1)).unwrap();
        assert_eq!(moved.record.origin, Origin::Placed);
        assert_eq!(d.get(8).unwrap().records[&1].origin, Origin::Placed);
        let holder = d.get(7).unwrap();
        assert!(!holder.records.contains_key(&1));
        assert!(holder.given.contains(&1));
        // The holder's app's window is no longer its own anywhere.
        assert!(!holder.is_stray(wechat(1), false));
        assert!(!d.owned_elsewhere(8, wechat(1)));
        assert_eq!(d.held_by(8, wechat(1), None), None);
        // Asking for it back is the same request the other way.
        assert_eq!(d.held_by(7, wechat(1), Some(8)).map(|h| h.display), Some(8));
    }

    #[test]
    fn keep_and_timeout_leave_the_window_with_its_holder() {
        let mut d = two_sessions();
        d.get_mut(7)
            .unwrap()
            .claim(wechat(1), Origin::Launched, None);
        let held = d.held_by(8, wechat(1), Some(7)).unwrap();
        let (_, mut rx) = d.request_window(8, named(1), Some(held.clone())).unwrap();
        assert_eq!(d.answer(8, Kind::Window, None, Answer::Keep), Ok(vec![]));
        assert_eq!(rx.try_recv().unwrap(), Some(Resolution::Declined));
        let (request, mut rx) = d.request_window(8, named(1), Some(held)).unwrap();
        assert!(d.time_out_window(8, request));
        assert_eq!(rx.try_recv().unwrap(), Some(Resolution::TimedOut));
        let holder = d.get(7).unwrap();
        assert!(holder.records.contains_key(&1) && holder.given.is_empty());
        assert!(!d.get(8).unwrap().records.contains_key(&1));
    }

    #[test]
    fn a_takeover_on_the_holder_still_lets_the_user_hand_it_over() {
        let mut d = two_sessions();
        d.get_mut(7)
            .unwrap()
            .claim(wechat(1), Origin::Launched, None);
        d.begin_takeover(7);
        let held = d.held_by(8, wechat(1), Some(7)).unwrap();
        let (_, mut rx) = d.request_window(8, named(1), Some(held)).unwrap();
        d.answer(8, Kind::Window, None, Answer::Give).unwrap();
        assert!(matches!(
            rx.try_recv().unwrap(),
            Some(Resolution::HandedOver(_))
        ));
        assert!(d.transfer(7, 8, wechat(1)).is_ok());
        assert!(d.get(7).unwrap().takeover, "the Takeover goes on");
    }

    #[test]
    fn hand_over_moves_a_window_out_of_review() {
        let mut d = two_sessions();
        d.get_mut(7)
            .unwrap()
            .claim(wechat(1), Origin::Launched, None);
        d.end(7, EndReason::Finished);
        let held = d.held_by(8, wechat(1), Some(7)).unwrap();
        assert_eq!(held.place, Place::Review);
        d.transfer(held.display, 8, wechat(1)).unwrap();
        assert!(d.get(7).unwrap().records.is_empty());
        assert!(d.get(8).unwrap().records.contains_key(&1));
    }

    #[test]
    fn an_instruction_moves_it_only_when_it_names_the_app() {
        let names = ["WeChat", "微信", "com.tencent.xinWeChat"];
        assert!(names_window("give the WeChat window to Codex", &names));
        assert!(names_window("Take wechat.", &names));
        assert!(names_window("把微信给它", &names));
        assert!(names_window("use com.tencent.xinWeChat", &names));
        assert!(!names_window("go ahead", &names));
        assert!(!names_window("take my browser", &names));
        assert!(!names_window("wechatty", &names));
        // Whole words only: a name inside another word names nothing.
        assert!(!names_window("check my email", &["Mail", "com.apple.mail"]));
        assert!(names_window("check my mail", &["Mail"]));
        assert!(!names_window("search for flights", &["Arc"]));
        assert!(!names_window(
            "show the error messages",
            &["Message", "Messenger"]
        ));
        // A name of several words counts only whole and in order.
        assert!(names_window(
            "open visual studio code",
            &["Visual Studio Code"]
        ));
        assert!(!names_window("open the studio", &["Visual Studio Code"]));
        // Titles aren't names: the window titled New Tab isn't named.
        assert!(!names_window(
            "open a new tab",
            &["Safari", "com.apple.Safari"]
        ));
        // A one-letter name matches nothing.
        assert!(!names_window("a window", &["A", " "]));
    }

    #[test]
    fn a_window_authorization_never_covers_another_sessions_window() {
        let mut d = two_sessions();
        d.access_mut(8).unwrap().grant_all();
        d.get_mut(7)
            .unwrap()
            .claim(wechat(1), Origin::Launched, None);
        let grant = Authority::Grant {
            bundle_id: Some("com.tencent.xinWeChat".into()),
        };
        assert_eq!(
            d.may_hand_over(8, wechat(1), &grant),
            Err(Refusal::Elsewhere)
        );
        assert_eq!(
            d.may_hand_over(8, wechat(1), &Authority::Once),
            Err(Refusal::Elsewhere)
        );
        assert!(d.held_by(8, wechat(1), None).is_some());
    }

    #[test]
    fn a_handover_to_the_holder_still_returns_to_the_user() {
        let mut d = two_sessions();
        let ticket = d
            .hand_over(7, wechat(1), &Authority::User, Some(home()))
            .unwrap();
        assert!(d.commit_hand_over(7, &ticket, None));
        let moved = d.transfer(7, 8, wechat(1)).unwrap();
        assert_eq!(moved.record.origin, Origin::HandedOver);
        let record = &d.get(8).unwrap().records[&1];
        assert_eq!(record.home, Some(home()));
        assert!(d.get(7).unwrap().handovers().is_empty());
        // When the asker stops, it goes home to the user, not to the holder.
        d.end(8, EndReason::Finished);
        assert_eq!(d.handovers_at_end(8), vec![wechat(1)]);
    }

    #[test]
    fn a_failed_move_puts_both_records_back() {
        let mut d = two_sessions();
        d.get_mut(7)
            .unwrap()
            .claim(wechat(1), Origin::Launched, None);
        d.get_mut(7)
            .unwrap()
            .set_disposition(wechat(1), crate::model::Disposition::Keep);
        let before = d.get(7).unwrap().records[&1].clone();
        let moved = d.transfer(7, 8, wechat(1)).unwrap();
        d.undo_transfer(moved);
        assert_eq!(d.get(7).unwrap().records.get(&1), Some(&before));
        assert!(d.get(7).unwrap().given.is_empty());
        assert!(!d.get(8).unwrap().records.contains_key(&1));
    }

    #[test]
    fn a_failed_move_marked_by_a_regather_still_puts_both_records_back() {
        let mut d = two_sessions();
        d.get_mut(7)
            .unwrap()
            .claim(wechat(1), Origin::Launched, None);
        let before = d.get(7).unwrap().records[&1].clone();
        let moved = d.transfer(7, 8, wechat(1)).unwrap();
        // A regather on display 8 marks the window while the move runs.
        d.mark_left_on(8, 1, true);
        d.undo_transfer(moved);
        assert_eq!(d.get(7).unwrap().records.get(&1), Some(&before));
        assert!(!d.get(8).unwrap().records.contains_key(&1));
    }

    /// Holder session "holder" with displays 7 and 9; asker 8.
    fn holder_with_two_displays() -> Displays<()> {
        let mut d = two_sessions();
        d.add(
            9,
            "d9".into(),
            (800.0, 600.0),
            Some(owner("holder", "Claude Code", "task B 2", 1)),
            (),
        );
        d
    }

    #[test]
    fn no_display_of_the_holders_session_takes_a_given_window_back() {
        // The holder started the app on display 9 and moved its window to
        // display 7 (ADR 0016): 9 still has the app's pid.
        let mut d = holder_with_two_displays();
        d.get_mut(9).unwrap().started.insert(30);
        d.get_mut(9)
            .unwrap()
            .claim(wechat(1), Origin::Launched, None);
        d.move_between(9, 7, wechat(1), true).unwrap();
        d.transfer(7, 8, wechat(1)).unwrap();
        let other = d.get(9).unwrap();
        assert!(!other.is_stray(wechat(1), false), "not 9's stray");
        assert!(!other.holds(wechat(1)));
        assert!(!d.owned_elsewhere(8, wechat(1)));
        // Once the window reaches the user's screen, no holder is named.
        d.get_mut(8).unwrap().forget(1);
        assert_eq!(d.held_by(8, wechat(1), None), None);
    }

    #[test]
    fn a_given_window_stays_given_when_the_holder_ends_its_display() {
        let mut d = holder_with_two_displays();
        d.get_mut(7).unwrap().started.insert(30);
        d.get_mut(7)
            .unwrap()
            .claim(wechat(1), Origin::Launched, None);
        d.transfer(7, 8, wechat(1)).unwrap();
        // The holder ends display 7 with end_display: its apps go to 9.
        assert!(d.end(7, EndReason::Finished));
        let next = d.get(9).unwrap();
        assert!(next.started.contains(&30));
        assert!(!next.is_stray(wechat(1), false));
        assert!(!next.holds(wechat(1)));
    }

    #[test]
    fn hand_over_after_the_holder_sent_a_handover_home_is_the_users() {
        let mut d = two_sessions();
        let ticket = d
            .hand_over(7, wechat(1), &Authority::User, Some(home()))
            .unwrap();
        assert!(d.commit_hand_over(7, &ticket, None));
        assert!(d.held_by(8, wechat(1), Some(7)).is_some());
        // The holder ends while the card is open: its Handover goes home
        // as Take Back sends it.
        assert!(d.end(7, EndReason::Finished));
        for target in d.handovers_at_end(7) {
            d.give_back(7, target).unwrap();
        }
        // On the user's screen it is theirs: no holder, and the user's Hand
        // Over makes it a Handover with its return location again.
        assert_eq!(d.held_by(8, wechat(1), None), None);
        let ticket = d
            .hand_over(8, wechat(1), &Authority::User, Some(home()))
            .unwrap();
        assert!(d.commit_hand_over(8, &ticket, None));
        let record = &d.get(8).unwrap().records[&1];
        assert_eq!(
            (record.origin, record.home.clone()),
            (Origin::HandedOver, Some(home()))
        );
        // A display swept away since says so plainly.
        d.remove(7);
        let gone = d.transfer(7, 8, wechat(2)).unwrap_err();
        assert!(gone.contains("closed while the user decided"), "{gone}");
    }

    #[test]
    fn a_second_asker_hears_the_current_holder() {
        let mut d = two_sessions();
        d.add(
            10,
            "d10".into(),
            (800.0, 600.0),
            Some(owner("third", "Gemini", "task C", 3)),
            (),
        );
        d.get_mut(7)
            .unwrap()
            .claim(wechat(1), Origin::Launched, None);
        let first = d.held_by(10, wechat(1), Some(7)).unwrap();
        assert_eq!(first.display, 7);
        let moved = d.transfer(7, 8, wechat(1)).unwrap();
        // While the window moves, a second move waits.
        assert!(d.transfer(8, 10, wechat(1)).is_err());
        d.finish_transfer(&moved);
        // On answer, C's card looks again: Codex has it now, not task B.
        let now = d.held_by(10, wechat(1), Some(8)).unwrap();
        assert_eq!((now.display, now.label.as_str()), (8, "Codex · task A"));
        assert_ne!(now.display, first.display);
        assert!(d.transfer(8, 10, wechat(1)).is_ok());
    }

    #[test]
    fn hand_over_of_a_users_window_another_session_took_meanwhile_moves_nothing() {
        let mut d = two_sessions();
        let (_, mut rx) = d.request_window(8, named(1), None).unwrap();
        // While the card is open, display 7's session places the window.
        d.get_mut(7).unwrap().claim(wechat(1), Origin::Placed, None);
        assert_eq!(d.answer(8, Kind::Window, None, Answer::Give), Ok(vec![]));
        assert_eq!(rx.try_recv().unwrap(), Some(Resolution::Claimed));
        assert!(!d.get(8).unwrap().records.contains_key(&1));
        // The asker asks again, naming the session that has it.
        assert_eq!(d.held_by(8, wechat(1), Some(7)).map(|h| h.display), Some(7));
    }

    #[test]
    fn a_window_back_with_its_session_is_held_on_every_display_of_it() {
        // B (7, 9) has it, A (8) takes it, B gets it back by card, then B
        // moves it to its other display.
        let mut d = holder_with_two_displays();
        d.get_mut(7)
            .unwrap()
            .claim(wechat(1), Origin::Launched, None);
        let away = d.transfer(7, 8, wechat(1)).unwrap();
        d.finish_transfer(&away);
        assert!(d.get(9).unwrap().given.contains(&1));
        let back = d.transfer(8, 7, wechat(1)).unwrap();
        d.finish_transfer(&back);
        assert!(d.get(7).unwrap().given.is_empty());
        assert!(d.get(9).unwrap().given.is_empty(), "the whole session");
        d.move_between(7, 9, wechat(1), true).unwrap();
        let other = d.get(9).unwrap();
        assert!(other.holds(wechat(1)) && other.given.is_empty());
        // Another session's grant can't take it from the user's screen.
        assert!(d.owned_elsewhere(8, wechat(1)));
    }

    #[test]
    fn transfer_refuses_the_sessions_own_display_and_an_ended_asker() {
        let mut d = two_sessions();
        assert!(d.transfer(8, 8, wechat(1)).is_err());
        d.end(8, EndReason::Finished);
        assert!(d.transfer(7, 8, wechat(1)).is_err());
    }

    #[test]
    fn declined_and_timed_out_messages_name_the_holder() {
        let held = Held {
            display: 7,
            label: "Claude Code · Book flights".into(),
            agent: "Claude Code".into(),
            place: Place::Display,
            status: None,
        };
        let declined = declined_message("Chrome", &held);
        assert!(
            declined.contains("Claude Code · Book flights"),
            "{declined}"
        );
        let timed_out = timed_out_message("Chrome", 60.0, Some(&held));
        assert!(
            timed_out.contains("Claude Code · Book flights") && timed_out.contains("60 s"),
            "{timed_out}"
        );
        let review = Held {
            place: Place::Review,
            ..held
        };
        assert!(
            timed_out_message("Chrome", 60.0, Some(&review)).contains("waiting for their review")
        );
        assert!(!timed_out_message("Chrome", 60.0, None).contains("held by"));
    }

    #[test]
    fn holder_status_distinguishes_idle_hung_and_dead_sessions_and_expires_after_grace() {
        let mut d = two_sessions();
        let target = wechat(1);
        d.get_mut(7)
            .unwrap()
            .claim(target, Origin::HandedOver, Some(home()));

        // 1. Idle session: call finished 40 minutes ago, connection still open.
        d.sessions.note_call_start("holder", 1_000);
        d.sessions.note_call_end("holder", 2_000);
        let idle_held = d
            .held_by_at(8, target, Some(7), 2_000 + 40 * 60_000)
            .unwrap();
        assert_eq!(
            idle_held.status.unwrap().liveness,
            Liveness::Idle { idle_secs: 2_400 }
        );

        // 2. Hung / long-running call in flight: started 45s ago, connection open.
        let t_call = 2_500_000;
        d.sessions.note_call_start("holder", t_call);
        let hung_held = d.held_by_at(8, target, Some(7), t_call + 45_000).unwrap();
        assert_eq!(
            hung_held.status.unwrap().liveness,
            Liveness::InFlight { busy_secs: 45 }
        );

        // 3. Disconnected session within grace period: reports closed connection,
        // allows reconnect within grace, and expires + returns Handovers after grace.
        let t_disc = t_call + 50_000;
        assert_eq!(d.connection_disconnected(1, t_disc), 1);
        assert_eq!(
            d.expire_disconnected(t_disc + 1_500, 2_000),
            Vec::<DisplayId>::new()
        );
        let disc_held = d.held_by_at(8, target, Some(7), t_disc + 1_500).unwrap();
        assert_eq!(
            disc_held.status.unwrap().liveness,
            Liveness::Disconnected {
                disconnected_secs: 1
            }
        );

        // Reconnecting within the grace period rebinds the display and keeps its Handover.
        assert_eq!(d.rebind_disconnected("holder", 9, t_disc + 1_800), vec![7]);
        assert_eq!(
            d.expire_disconnected(t_disc + 5_000, 2_000),
            Vec::<DisplayId>::new()
        );
        assert!(d.get(7).unwrap().is_live());
        assert_eq!(
            d.holder_status_at(7, t_disc + 5_000).unwrap().liveness,
            Liveness::Idle { idle_secs: 3 }
        );

        // Disconnecting again without reconnecting expires after grace and returns Handovers.
        let t_disc2 = t_disc + 6_000;
        assert_eq!(d.connection_disconnected(9, t_disc2), 1);
        assert_eq!(d.expire_disconnected(t_disc2 + 2_000, 2_000), vec![7]);
        assert_eq!(d.get(7).unwrap().ended, Some(EndReason::Disconnected));
        assert_eq!(d.handovers_at_end(7), vec![target]);
    }

    #[test]
    fn two_sessions_asking_for_the_same_window_resolve_first_and_reprompt_second_with_holder() {
        let mut d = Displays::default();
        d.add(
            7,
            "d7".into(),
            (800.0, 600.0),
            Some(owner("s1", "Claude Code", "Draft reply", 1)),
            (),
        );
        d.add(
            8,
            "d8".into(),
            (800.0, 600.0),
            Some(owner("s2", "Codex", "Summarize chat", 2)),
            (),
        );
        d.sessions.note_call_start("s1", 1_000);
        d.sessions.note_call_end("s1", 2_000);

        let target = wechat(77);
        let (req1, mut rx1) = d.request_window(7, named(77), None).unwrap();
        let (req2, mut rx2) = d.request_window(8, named(77), None).unwrap();

        // User approves s1 first; s1 receives HandOver and claims the window.
        let effects1 = d.answer(7, Kind::Window, Some(req1), Answer::Give).unwrap();
        assert_eq!(effects1.len(), 1);
        assert!(matches!(
            rx1.try_recv().unwrap(),
            Some(Resolution::HandedOver(_))
        ));
        d.get_mut(7)
            .unwrap()
            .claim(target, Origin::HandedOver, Some(home()));

        // User then clicks Give on s2's card: s2 gets Resolution::Claimed with no
        // silent transfer, and held_by_at names s1 so s2 re-prompts naming s1.
        let effects2 = d.answer(8, Kind::Window, Some(req2), Answer::Give).unwrap();
        assert!(effects2.is_empty());
        assert_eq!(rx2.try_recv().unwrap(), Some(Resolution::Claimed));
        let now_held = d.held_by_at(8, target, Some(7), 12_000).unwrap();
        assert_eq!(now_held.label, "Claude Code · Draft reply");
        assert_eq!(
            now_held.status.unwrap().liveness,
            Liveness::Idle { idle_secs: 10 }
        );
    }

    #[test]
    fn record_backed_ownership_holds_across_display_moves_and_active_takeover() {
        let mut d = two_sessions();
        let target = wechat(1);
        d.get_mut(7).unwrap().claim(target, Origin::Placed, None);
        // Display 7 enters Takeover, then a display reconfiguration transiently
        // places display 8's viewport over target's coordinates before AX
        // finishes shifting target with display 7.
        d.begin_takeover(7);
        assert!(d.get(7).unwrap().takeover);

        let displays = [
            (1, Rect::new(0.0, 0.0, 2560.0, 1440.0), false),
            (7, Rect::new(2560.0, -600.0, 800.0, 600.0), true),
            (8, Rect::new(3360.0, -600.0, 800.0, 600.0), true),
        ];
        let bounds_on_8 = Rect::new(3420.0, -520.0, 400.0, 300.0);
        // Even though `bounds_on_8` sits geometrically on display 8, the
        // centralized `effective_agent_display` / `held_by_bounds_at` rule
        // resolves ownership to display 7 everywhere (M4).
        assert_eq!(
            d.held_by_bounds_at(7, target, &bounds_on_8, &displays, 1_000),
            None
        );
        d.add(
            9,
            "Agent Screen 3".into(),
            (1280.0, 800.0),
            Some(owner("s3", "Observer", "Peek", 3)),
            (),
        );
        let held_raw = d
            .held_by_bounds_at(9, target, &bounds_on_8, &displays, 1_000)
            .expect("held by 7, not 8");
        assert_eq!(held_raw.display, 7);

        // `recorded_owners()` and `recorded_display_of()` share one tie-break (M4).
        let dup = wechat(99);
        d.get_mut(7).unwrap().claim(dup, Origin::Placed, None);
        d.get_mut(8).unwrap().claim(dup, Origin::Placed, None);
        assert_eq!(
            d.recorded_owners().get(&dup.window_id).copied(),
            d.recorded_display_of(dup.window_id)
        );

        let held = d
            .held_by_bounds_at(8, target, &bounds_on_8, &displays, 1_000)
            .expect("still held by 7");
        assert_eq!(held.display, 7);
        assert_eq!(held.place, Place::Display);
        assert!(d.get(7).unwrap().takeover);
    }

    #[test]
    fn rebind_on_any_call_and_overlapping_connection_keep_session_displays_alive() {
        let mut d = two_sessions();
        let target = wechat(31);
        d.get_mut(7)
            .unwrap()
            .claim(target, Origin::HandedOver, Some(home()));

        // Case 1 (M1): connection 1 closes; reconnected client on connection 9
        // calls a non-create_display tool (`rebind_disconnected`) within grace.
        assert_eq!(d.connection_disconnected(1, 10_000), 1);
        assert_eq!(d.rebind_disconnected("holder", 9, 10_800), vec![7]);
        assert_eq!(
            d.expire_disconnected(13_000, 2_000),
            Vec::<DisplayId>::new()
        );
        assert!(d.get(7).unwrap().is_live());

        // Case 2 (ADR 0016): new MCP connection 11 speaks for `holder` BEFORE old
        // connection 9's close arrives (even if 9 speaks once more before closing).
        // Closing 9 moves display 7 to 11 instead of starting a grace timer.
        assert_eq!(
            d.rebind_disconnected("holder", 11, 14_000),
            Vec::<DisplayId>::new()
        );
        assert_eq!(
            d.rebind_disconnected("holder", 9, 14_100),
            Vec::<DisplayId>::new()
        );
        assert_eq!(d.connection_disconnected(9, 14_200), 0);
        assert_eq!(d.get(7).unwrap().disconnected_at_ms, None);
        assert_eq!(d.get(7).unwrap().owner.as_ref().unwrap().connection, 11);
        assert_eq!(
            d.expire_disconnected(20_000, 2_000),
            Vec::<DisplayId>::new()
        );
        assert!(d.get(7).unwrap().is_live());
    }

    #[test]
    fn two_sessions_asking_for_window_held_by_another_session() {
        let mut d = two_sessions();
        d.add(
            9,
            "Agent Screen 3".into(),
            (1280.0, 800.0),
            Some(owner("s3", "Cursor", "Triage", 3)),
            (),
        );
        let target = wechat(88);
        d.get_mut(7)
            .unwrap()
            .claim(target, Origin::HandedOver, Some(home()));
        d.sessions.note_call_end("holder", 1_000);
        d.sessions.note_call_end("asker", 1_500);
        d.sessions.note_call_end("s3", 1_800);

        // Both `asker` (display 8) and `s3` (display 9) ask for `holder`'s window on 7.
        let held_for_b = d.held_by_at(8, target, Some(7), 2_000).unwrap();
        let held_for_c = d.held_by_at(9, target, Some(7), 2_000).unwrap();
        assert_eq!(held_for_b.display, 7);
        assert_eq!(held_for_c.display, 7);

        let (req_b, mut rx_b) = d
            .request_window(8, named(88), Some(held_for_b.clone()))
            .unwrap();
        let (req_c, mut rx_c) = d
            .request_window(9, named(88), Some(held_for_c.clone()))
            .unwrap();

        // User approves `asker` first; `decide_after_hand_over` confirms the
        // holder on 7 still matches `held_for_b`, so `asker` transfers 7 -> 8.
        let _ = d
            .answer(8, Kind::Window, Some(req_b), Answer::Give)
            .unwrap();
        assert!(matches!(
            rx_b.try_recv().unwrap(),
            Some(Resolution::HandedOver(_))
        ));
        let now_for_b = d
            .held_by_at(8, target, Some(7), 2_500)
            .map_or(NowState::Unheld::<()>, NowState::Held);
        assert_eq!(
            decide_after_hand_over(now_for_b, Some(&held_for_b)),
            HandOverAction::Transfer(d.held_by_at(8, target, Some(7), 2_500).unwrap())
        );
        assert!(d.transfer(7, 8, target).is_ok());

        // User then clicks Give on `s3`'s card (which named `holder` on display 7).
        // `decide_after_hand_over` compares `now` (display 8, `asker`) against
        // `held_for_c` (display 7, `holder`) and returns `AskAgain` naming `asker`.
        let _ = d
            .answer(9, Kind::Window, Some(req_c), Answer::Give)
            .unwrap();
        assert!(matches!(
            rx_c.try_recv().unwrap(),
            Some(Resolution::HandedOver(_))
        ));
        let now_for_c = d
            .held_by_at(9, target, Some(8), 3_000)
            .map_or(NowState::Unheld::<()>, NowState::Held);
        match decide_after_hand_over(now_for_c, Some(&held_for_c)) {
            HandOverAction::AskAgain(new_holder) => {
                assert_eq!(new_holder.display, 8);
                assert_eq!(new_holder.status.unwrap().session_key, "asker");
            }
            other => panic!("expected AskAgain naming asker, got {other:?}"),
        }
    }

    #[test]
    fn takeover_blocks_session_moves_and_grants_while_shifting_windows_once() {
        use crate::arrangement::ReparkState;
        use crate::viewer_press::{dragged_window_origin, rebase_grab_for_display};

        let mut d = two_sessions();
        d.add(
            10,
            "Agent Screen 4".into(),
            (1280.0, 800.0),
            Some(owner("holder", "Claude Code", "Second workspace", 1)),
            (),
        );
        d.sessions.get_mut("holder").unwrap().access.grant_all();
        let rec_win = wechat(41);
        let user_win = wechat(43);
        let sheet_win = WindowTarget {
            pid: 900,
            window_id: 42,
        };
        d.claim_on(7, rec_win, Origin::Placed, None);

        // User begins Takeover on display 7: Window Authorization grant hand-overs
        // onto 7 and same-session `move_between` off 7 are both refused.
        d.begin_takeover(7);
        assert_eq!(
            d.may_hand_over(7, user_win, &Authority::Grant { bundle_id: None }),
            Err(Refusal::Takeover)
        );
        assert!(d.move_between(7, 10, rec_win, true).is_err());

        let user_rect = Rect::new(0.0, 0.0, 2560.0, 1440.0);
        let old_7 = Rect::new(2560.0, -800.0, 1280.0, 800.0);
        let new_7 = Rect::new(3840.0, -800.0, 1280.0, 800.0);
        // Display 8 moves into `old_7`'s slot before AX shifts `rec_win`;
        // `held_by_bounds_at` still attributes `rec_win` to display 7, and
        // `move_between` off 7 remains blocked by Takeover.
        let displays_mid_move = [
            (1, user_rect, false),
            (7, new_7, true),
            (8, old_7, true),
            (10, Rect::new(5120.0, -800.0, 1280.0, 800.0), true),
        ];
        let rec_frame = Rect::new(2660.0, -700.0, 500.0, 400.0);
        let sheet_frame = Rect::new(2740.0, -640.0, 320.0, 200.0);
        assert_eq!(
            d.held_by_bounds_at(8, rec_win, &rec_frame, &displays_mid_move, 1_000)
                .map(|h| h.display),
            Some(7)
        );
        assert!(d.move_between(7, 10, rec_win, true).is_err());

        let mut repark = ReparkState::default();
        repark.note_adopted(7, old_7);
        let owners = d.recorded_owners();
        let (gen1, _) = repark.begin(&[7]).unwrap();
        assert_eq!(repark.begin(&[7]), None);

        let (shifts, _) = repark.plan_shifts(
            gen1,
            &[7],
            &[(7, new_7)],
            &[user_rect],
            &[
                (rec_win, rec_frame, owners.get(&rec_win.window_id).copied()),
                (
                    sheet_win,
                    sheet_frame,
                    owners.get(&sheet_win.window_id).copied(),
                ),
            ],
        );
        assert_eq!(
            shifts,
            vec![
                (rec_win, Rect::new(3940.0, -700.0, 500.0, 400.0)),
                (sheet_win, Rect::new(4020.0, -640.0, 320.0, 200.0)),
            ]
        );
        assert!(repark.finish(gen1));

        let (gen2, _) = repark.begin(&[7]).unwrap();
        let (shifts2, _) = repark.plan_shifts(
            gen2,
            &[7],
            &[(7, new_7)],
            &[user_rect],
            &[
                (rec_win, Rect::new(3940.0, -700.0, 500.0, 400.0), Some(7)),
                (sheet_win, Rect::new(4020.0, -640.0, 320.0, 200.0), None),
            ],
        );
        assert!(shifts2.is_empty());
        assert!(!repark.finish(gen2));
        assert_eq!(
            d.may_hand_over(7, user_win, &Authority::Grant { bundle_id: None }),
            Err(Refusal::Takeover)
        );

        // An active Viewer title-bar drag during the move rebases onto `new_7`.
        let (rf, rfrom, rto, rarea) = rebase_grab_for_display(
            rec_frame,
            (2760.0, -685.0),
            (3840.0 + 250.0, -800.0 + 145.0),
            old_7,
            new_7,
        );
        assert_eq!(
            dragged_window_origin(rf, rfrom, rto, rarea),
            (3840.0 + 150.0, -800.0 + 130.0)
        );
    }

    #[test]
    fn stranded_window_on_review_display_transfers_and_undoes_cleanly() {
        let mut d = Displays::<()>::default();
        d.add(
            7,
            "d7".into(),
            (1440.0, 900.0),
            Some(owner("s1", "Claude Code", "Mail", 1)),
            (),
        );
        d.add(
            8,
            "d8".into(),
            (1600.0, 1000.0),
            Some(owner("s1", "Claude Code", "Mail", 1)),
            (),
        );
        let w = WindowTarget {
            pid: 42,
            window_id: 469635,
        };
        let saved_home = home();
        d.claim_on(7, w, Origin::HandedOver, Some(saved_home.clone()));
        assert!(d.end(7, EndReason::Finished));
        // Simulate a failed handover return that left `w` marked returned and
        // unrecorded while physically still parked on Review Display 7 (#414).
        let _ = d.give_back(7, w);
        assert!(d.get(7).unwrap().returned.contains(&w.window_id));
        assert!(!d.get(7).unwrap().holds(w));

        // Strict transfer still refuses without physical-presence confirmation.
        assert!(d.transfer(7, 8, w).is_err());

        // Confirmed stranded Review Display transfer succeeds (even for the same
        // session that ended display 7), clears returned, and preserves exact
        // Origin::HandedOver AND original home from `returned_records`.
        let moved = d
            .transfer_stranded_on_review(7, 8, w)
            .expect("stranded review transfer");
        assert!(!d.get(7).unwrap().returned.contains(&w.window_id));
        let transferred = d.get(8).unwrap().records.get(&w.window_id).unwrap();
        assert_eq!(transferred.origin, Origin::HandedOver);
        assert_eq!(transferred.home.as_ref(), Some(&saved_home));

        // Rolling back restores `7.returned` and `7.returned_records`, and
        // removes the provisional record on 8.
        d.undo_transfer(moved);
        assert!(d.get(7).unwrap().returned.contains(&w.window_id));
        assert_eq!(
            d.get(7)
                .unwrap()
                .returned_records
                .get(&w.window_id)
                .and_then(|r| r.home.as_ref()),
            Some(&saved_home)
        );
        assert!(!d.get(8).unwrap().records.contains_key(&w.window_id));

        // A previously Launched or Found window marked returned on `from`
        // transfers as Origin::Placed (ADR 0017), even if another ended display
        // holds a stale HandedOver record for the same window id, and rolling
        // back restores `from`'s exact original origin into `returned_records`.
        d.add(
            10,
            "d10".into(),
            (1280.0, 800.0),
            Some(owner("s3", "Claude Code", "Stale", 3)),
            (),
        );
        for (idx, orig) in [Origin::Placed, Origin::Launched, Origin::Found]
            .into_iter()
            .enumerate()
        {
            let sw = WindowTarget {
                pid: 42,
                window_id: 469636 + idx as u32,
            };
            d.claim_on(10, sw, Origin::HandedOver, Some(saved_home.clone()));
            let _ = d.end(10, EndReason::Finished);
            d.claim_on(7, sw, orig, None);
            let _ = d.give_back(7, sw);
            let moved_sw = d
                .transfer_stranded_on_review(7, 8, sw)
                .expect("stranded non-handover transfer");
            let rec_sw = d.get(8).unwrap().records.get(&sw.window_id).unwrap();
            assert_eq!(rec_sw.origin, Origin::Placed);
            assert!(rec_sw.home.is_none());
            d.undo_transfer(moved_sw);
            assert_eq!(
                d.get(7)
                    .unwrap()
                    .returned_records
                    .get(&sw.window_id)
                    .map(|r| r.origin),
                Some(orig)
            );
        }

        // A live display with `returned` set is never bypassed even by the review helper.
        d.add(
            9,
            "d9".into(),
            (1280.0, 800.0),
            Some(owner("s2", "Codex", "Other", 2)),
            (),
        );
        d.get_mut(9).unwrap().returned.insert(w.window_id);
        assert!(d.transfer_stranded_on_review(9, 8, w).is_err());

        // If a different live display currently holds `w`, stranded review recovery
        // from ended display 7 must fail instead of stealing from live display 9.
        d.get_mut(9).unwrap().returned.remove(&w.window_id);
        d.claim_on(9, w, Origin::Placed, None);
        assert!(d.transfer_stranded_on_review(7, 8, w).is_err());
        assert!(d.get(9).unwrap().records.contains_key(&w.window_id));
    }

    #[test]
    fn timed_out_message_with_includes_mode_reason_and_card_location() {
        let held = Held {
            display: 7,
            label: "Claude Code · Mail".into(),
            agent: "Claude Code".into(),
            place: Place::Review,
            status: None,
        };
        let msg = timed_out_message_with(
            "Microsoft Outlook",
            60.0,
            Some(&held),
            crate::autonomy::Mode::Auto,
            Some(crate::autonomy::AskReason::ReviewWindowInAuto),
        );
        assert!(msg.contains("autonomy_mode: auto"), "{msg}");
        assert!(msg.contains("asks_because: review_window_in_auto"), "{msg}");
        assert!(msg.contains("menu bar icon"), "{msg}");
    }

    #[test]
    fn undo_transfer_does_not_restore_source_after_destination_take_back() {
        let mut d = two_sessions();
        d.get_mut(7)
            .unwrap()
            .claim(wechat(1), Origin::Launched, None);
        let moved = d.transfer(7, 8, wechat(1)).unwrap();
        // User takes the window back (or steps in on a reopened window) on `to`.
        d.give_back(8, wechat(1)).unwrap();
        d.undo_transfer(moved);
        assert!(!d.get(7).unwrap().records.contains_key(&1));
        assert!(d.get(7).unwrap().returned.contains(&1));
        assert!(!d.get(8).unwrap().records.contains_key(&1));
        assert!(d.get(8).unwrap().returned.contains(&1));
    }
}
