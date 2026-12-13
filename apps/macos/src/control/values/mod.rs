//! `set_value`'s steps, by the control's role (#79). A closed pop-up button
//! takes its item's title as type-ahead; a web page's select in a Chromium
//! app with a DevTools pipe (ADR 0010) is chosen through the pipe instead,
//! with no item in between, and one without the pipe takes type-ahead
//! while posted keys reach the agent's window only. A combo box takes `AXValue`, then `AXConfirm`;
//! anything else takes `AXValue`. No step opens a menu: an open menu takes
//! the user's keyboard (ADR 0001). Each step checks for a Takeover first,
//! and so does the job that sends it, so nothing more goes out once the
//! user has the display. Tests stand in for the AX and input calls; they
//! say nothing about which apps honor them.

use super::server::ControlError;
use crate::mac::ax::StringRead;
use agent_screen_model::devtools::Engine;
use agent_screen_model::selection::{ValueRoute, value_route};
use std::time::Duration;

mod popup;
use popup::popup;

/// What became of an `AXValue` write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Set {
    /// The element doesn't let clients change its value: nothing was sent.
    NotSettable,
    /// Accessibility definitely rejected the write before mutating (e.g.
    /// unsupported/illegal argument); safe to advise typing on a secure field.
    Refused,
    /// Accessibility reported an uncertain error or timeout (`Action::Unsure`):
    /// the write may still have landed, so never blindly advise typing again.
    Uncertain,
    Sent,
    /// The user took over before the write went out.
    Stopped,
}

/// What became of `AXConfirm`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Confirm {
    /// The element has no `AXConfirm` action, as a web page's combobox.
    Unsupported,
    Refused,
    Done,
    Stopped,
}

/// How far typing a title into a closed pop-up button went.
#[derive(Debug)]
pub(super) enum Typed {
    All,
    /// The user took over after this many characters.
    Stopped(usize),
    /// Another window of the app took key focus, or the button's window
    /// left the display, after this many characters.
    Interrupted(usize),
    /// The next key would have come too late to continue the search, and
    /// a space then would open the menu: stopped after this many.
    Slow(usize),
    /// Nothing was typed, for this reason.
    NotSent(ControlError),
}

/// What became of choosing a web page's select option through the pipe.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PageChoice {
    /// No pipe, or the point is in a frame from another site, which the
    /// pipe's script can't reach: nothing is typed instead.
    Unpiped,
    /// The pipe reached the page or frame at the point and found no
    /// select there, as for a button that opens a menu.
    NotSelect,
    /// The select at the point shows something other than accessibility
    /// said: nothing was chosen.
    Elsewhere,
    Chosen,
    Already,
    Missing {
        shown: String,
        near: Option<String>,
    },
    Disabled,
    /// The page didn't answer; the choice may have run.
    Unknown(String),
    Stopped,
}

/// What a closed pop-up is, read without opening it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct PopupFacts {
    /// None when accessibility couldn't tell: then no key goes out.
    pub in_web_page: Option<bool>,
    pub engine: Option<Engine>,
    /// Whether the app draws with AppKit; None when that can't be told.
    pub cocoa: Option<bool>,
    /// Whether posted keys reach the agent's window only (`Front::posts`).
    pub posts: bool,
    /// Whether the user may be working in another window of the app
    /// (`Front::shared`).
    pub shared: bool,
    /// Whether the pop-up button lists a menu or menu items among its
    /// children, as Chromium lists a select's options.
    pub holds_menu: bool,
}

/// The AX and input calls `set_value` makes. The jobs behind `set`,
/// `confirm` and `choose_in_page` check `stopped` again just before they
/// act.
pub(super) trait ValueAccess {
    async fn role(&mut self) -> Option<String>;
    fn stopped(&self) -> bool;
    async fn popup_facts(&mut self) -> PopupFacts;
    /// Choose the option of a Chromium page's select through the app's
    /// DevTools pipe; `shown` is what accessibility says it shows, to make
    /// sure the pipe found the same select.
    async fn choose_in_page(&mut self, title: &str, shown: &str) -> PageChoice;
    /// Type `keys`, which hold no space, into the closed pop-up.
    async fn type_popup(&mut self, keys: &str) -> Typed;
    async fn set(&mut self, value: &str) -> Set;
    async fn read(&mut self) -> Option<String>;
    /// Read `AXValue` while `self.now() < deadline` by keeping one AX read in
    /// flight for the full remaining budget while checking Takeover every
    /// `READ_SLICE`, returning `StringRead::Unavailable` on timeout, deadline,
    /// Takeover, or error rather than `NoValue`.
    async fn read_until(&mut self, deadline: Duration) -> StringRead;
    async fn confirm(&mut self) -> Confirm;
    async fn pause(&mut self, duration: Duration);
    /// Monotonic elapsed clock for settle budgets; fakes advance it
    /// deterministically in `read` and `pause` without real sleeps.
    fn now(&self) -> Duration;
    /// Whether the element is a password field (by role or subrole), whose
    /// `AXValue` reads back masked, so a read can't confirm a value set.
    fn is_secure(&self) -> bool {
        false
    }
}

/// How often `insert_text` reads `AXValue` while an app applies the text.
pub(super) const INSERT_POLL: Duration = Duration::from_millis(30);
/// Maximum wall-clock budget `insert_text` spends waiting for readback.
pub(super) const INSERT_BUDGET: Duration = Duration::from_millis(600);

/// Outcome of polling `AXValue` after an `AXSelectedText` write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum InsertOutcome {
    Applied,
    Stopped,
    /// Write succeeded and readback positively confirmed `AXValue` stayed equal
    /// to `before`: safe to suggest typing.
    Unchanged,
    /// Readback observed `AXValue` change from `before` (or `before` was
    /// unreadable while readback returned text, or a readable value disappeared
    /// into `NoValue`) without containing the exact inserted text: caller must
    /// inspect before retrying so text isn't typed twice.
    ChangedOther,
    /// Write returned an uncertain error/timeout (`Action::Unsure`) and readback
    /// could not positively verify the text landed (including secure, empty, or
    /// unreadable fields): caller must inspect before retrying.
    WriteUncertain,
    /// Write succeeded, but Accessibility timed out or errored before
    /// confirming whether the text landed: caller must inspect before retrying
    /// rather than blindly typing again.
    TimedOut,
}

/// Shortest remaining budget worth starting an AX read for (matches
/// `ax::MIN_READ_TIMEOUT` so a sub-10 ms remainder is never rounded up past
/// the caller's deadline).
const MIN_READ_BUDGET: Duration = crate::mac::ax::MIN_READ_TIMEOUT;
/// How often an in-flight AX readback checks for Takeover so a hung read
/// interrupts promptly without restarting a slower-than-100 ms AX call.
pub(super) const READ_SLICE: Duration = Duration::from_millis(100);

/// Whether text inserted through `AXSelectedText` shows in `AXValue`. An
/// app may show it a moment after the write returns, so poll strictly within
/// `INSERT_BUDGET`: pass the full remaining budget to `read` (keeping one AX
/// read in flight while checking Takeover every `READ_SLICE`), never start a
/// read with less than `MIN_READ_BUDGET` left, and check Takeover before and
/// after every read. Only a confirmed `StringRead::NoValue` (never
/// `Unavailable` / timeout, and never after a readable value was seen) counts
/// as an unreadable element succeeding.
/// Splice `insert` into `before` over the UTF-16 `(start, len)` selection range.
fn replace_utf16_range(before: &str, start: usize, len: usize, insert: &str) -> Option<String> {
    let units: Vec<u16> = before.encode_utf16().collect();
    let end = start.checked_add(len)?;
    if end > units.len() {
        return None;
    }
    let prefix = String::from_utf16(&units[..start]).ok()?;
    let suffix = String::from_utf16(&units[end..]).ok()?;
    Some(format!("{prefix}{insert}{suffix}"))
}

fn normalize_newlines(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
}

/// What a readback must show for an insert to count as applied, from what
/// the field held and had selected before the write.
struct Expected<'a> {
    needle: &'a str,
    replacement: Option<String>,
    replacement_norm: Option<String>,
    identity: bool,
    write_confirmed: bool,
}

impl<'a> Expected<'a> {
    fn new(
        before_text: Option<&str>,
        before_selection: Option<(usize, usize)>,
        value: &'a str,
        write_confirmed: bool,
    ) -> Self {
        let needle = if value.trim().is_empty() {
            value
        } else {
            value.trim()
        };
        let replacement = match (before_text, before_selection) {
            (Some(b), Some((start, len))) => replace_utf16_range(b, start, len, value),
            _ => None,
        };
        let replacement_norm = replacement.as_deref().map(normalize_newlines);
        let identity = before_selection.is_some_and(|(_, len)| len > 0)
            && before_text.is_some_and(|b| {
                replacement.as_deref() == Some(b)
                    || replacement_norm.as_deref() == Some(normalize_newlines(b).as_str())
            });
        Self {
            needle,
            replacement,
            replacement_norm,
            identity,
            write_confirmed,
        }
    }

    /// Whether `text` read back, with `before` readable, shows the insert.
    fn confirms(&self, before: &str, text: &str, matched_before: bool) -> bool {
        // When replacing a known non-empty pre-write selection,
        // require exact (or newline-normalized) match against
        // the expected replacement so an unrelated concurrent
        // edit like `"old abc"` -> `"new abc abc"` cannot spoof
        // `Applied`. Only fall back to occurrence-count increase
        // when no non-empty replacement target is known.
        let matches_replacement = self.replacement.as_deref().is_some_and(|exp| text == exp)
            || self
                .replacement_norm
                .as_deref()
                .is_some_and(|exp| normalize_newlines(text) == exp);
        if self.replacement.is_some() {
            if self.identity {
                // Replacing a non-empty selection with identical
                // text leaves `AXValue == before`; accept when
                // the write was positively confirmed instead of
                // returning `Unchanged` and advising retyping.
                self.write_confirmed && matches_replacement
            } else {
                !matched_before && matches_replacement
            }
        } else {
            !matched_before
                && text.matches(self.needle).count() > before.matches(self.needle).count()
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "value-insertion verifier threads before/after snapshots, selection, and timing inputs"
)]
pub(super) fn inserted_read(
    before: &StringRead,
    before_selection: Option<(usize, usize)>,
    value: &str,
    secure: bool,
    write_confirmed: bool,
    mut read: impl FnMut(Duration) -> StringRead,
    mut pause: impl FnMut(Duration),
    elapsed: impl Fn() -> Duration,
    stopped: impl Fn() -> bool,
) -> InsertOutcome {
    if stopped() {
        return InsertOutcome::Stopped;
    }
    if value.is_empty() {
        return if write_confirmed {
            InsertOutcome::Applied
        } else {
            InsertOutcome::WriteUncertain
        };
    }
    if secure {
        // Masked password fields expose no readable plaintext baseline; allow
        // confirmed non-whitespace inserts, but never claim a whitespace-only
        // insert applied without readback verification.
        return if write_confirmed && !value.trim().is_empty() {
            InsertOutcome::Applied
        } else {
            InsertOutcome::WriteUncertain
        };
    }
    let (before_text, before_unavailable) = match before {
        StringRead::Text(s) => (Some(s.as_str()), false),
        StringRead::NoValue => (None, false),
        StringRead::Unavailable => (None, true),
    };
    let before_known = before_text.is_some();
    let mut saw_readable = before_known;
    let mut saw_confirmed_change = false;
    let mut ran_read = false;
    let mut last_matched_before = false;
    let mut last_unavailable = false;
    let expect = Expected::new(before_text, before_selection, value, write_confirmed);
    let finish_unmatched = |saw_confirmed_change: bool,
                            ran_read: bool,
                            last_matched_before: bool,
                            last_unavailable: bool| {
        if saw_confirmed_change {
            InsertOutcome::ChangedOther
        } else if !write_confirmed {
            InsertOutcome::WriteUncertain
        } else if !ran_read || last_unavailable {
            InsertOutcome::TimedOut
        } else if before_known && last_matched_before {
            InsertOutcome::Unchanged
        } else {
            // Either `before` was unreadable/unavailable while readback
            // returned text, or a previously readable `before` disappeared
            // into `NoValue`: we have no positive proof the field stayed
            // unchanged.
            InsertOutcome::ChangedOther
        }
    };
    loop {
        if stopped() {
            return InsertOutcome::Stopped;
        }
        let remaining = INSERT_BUDGET.saturating_sub(elapsed());
        if remaining < MIN_READ_BUDGET {
            return finish_unmatched(
                saw_confirmed_change,
                ran_read,
                last_matched_before,
                last_unavailable,
            );
        }
        let now = read(remaining);
        ran_read = true;
        if stopped() {
            return InsertOutcome::Stopped;
        }
        match now {
            StringRead::NoValue if !saw_readable && !before_unavailable => {
                if write_confirmed && !value.trim().is_empty() {
                    return InsertOutcome::Applied;
                }
                last_matched_before = false;
                last_unavailable = false;
            }
            StringRead::Text(ref text) => {
                saw_readable = true;
                last_unavailable = false;
                let matched_before = before_text == Some(text.as_str());
                last_matched_before = matched_before;
                if before_text.is_some_and(|b| b != text.as_str()) {
                    saw_confirmed_change = true;
                }
                let confirmed_present = match before_text {
                    Some(b) => expect.confirms(b, text.as_str(), matched_before),
                    None if before_unavailable => {
                        // Baseline read timed out or errored: we cannot rule
                        // out that `needle` was already present before a
                        // no-op write, so never claim Applied.
                        false
                    }
                    None => {
                        write_confirmed && !value.trim().is_empty() && text.contains(expect.needle)
                    }
                };
                if confirmed_present {
                    return InsertOutcome::Applied;
                }
            }
            StringRead::NoValue => {
                last_matched_before = false;
                last_unavailable = false;
            }
            StringRead::Unavailable => {
                last_matched_before = false;
                last_unavailable = true;
            }
        }
        let remaining = INSERT_BUDGET.saturating_sub(elapsed());
        if remaining < INSERT_POLL + MIN_READ_BUDGET {
            return finish_unmatched(
                saw_confirmed_change,
                ran_read,
                last_matched_before,
                last_unavailable,
            );
        }
        pause(INSERT_POLL);
    }
}

#[cfg(test)]
#[expect(
    clippy::too_many_arguments,
    reason = "test helper mirrors inserted_read parameters without AX handles"
)]
pub(super) fn inserted(
    before: Option<&str>,
    value: &str,
    secure: bool,
    write_confirmed: bool,
    read: impl FnMut(Duration) -> StringRead,
    pause: impl FnMut(Duration),
    elapsed: impl Fn() -> Duration,
    stopped: impl Fn() -> bool,
) -> InsertOutcome {
    let baseline = match before {
        Some(s) => StringRead::Text(s.to_string()),
        None => StringRead::NoValue,
    };
    inserted_read(
        &baseline,
        None,
        value,
        secure,
        write_confirmed,
        read,
        pause,
        elapsed,
        stopped,
    )
}

/// `act`, unless the user took over since the caller looked.
#[cfg(test)]
pub(super) fn unless_stopped<T>(stopped: impl Fn() -> bool, act: impl FnOnce() -> T) -> Option<T> {
    (!stopped()).then(act)
}

fn check(access: &impl ValueAccess, display: u32) -> Result<(), ControlError> {
    if access.stopped() {
        return Err(ControlError::takeover(format!(
            "the user took over display {display} during set_value, and nothing more was sent; the value may already have changed. Call wait_for_control to wait until they hand it back."
        )));
    }
    Ok(())
}

/// What an element shows, for a message.
fn shown_text(shown: Option<&str>) -> String {
    match shown {
        Some(text) => format!("{text:?}"),
        None => "no readable value".into(),
    }
}

fn same(shown: &str, value: &str) -> bool {
    shown.replace('\r', "\n") == value.replace('\r', "\n")
}

/// Set the value; on success, a note for the agent, if any.
pub(super) async fn set_value(
    access: &mut impl ValueAccess,
    display: u32,
    value: &str,
) -> Result<Option<String>, ControlError> {
    check(access, display)?;
    let role = access.role().await;
    check(access, display)?;
    match value_route(role.as_deref()) {
        ValueRoute::PopupTypeAhead => popup(access, display, value).await,
        ValueRoute::ComboConfirm => {
            attribute(access, display, value, true).await?;
            combo(access, display, value).await.map(|()| None)
        }
        ValueRoute::Attribute => attribute(access, display, value, false)
            .await
            .map(|()| None),
    }
}

/// How long `attribute` waits for an app to show a value it took: Chromium
/// applies `AXValue` a turn later.
const APPLY: Duration = Duration::from_millis(1200);
const APPLY_POLL: Duration = Duration::from_millis(40);

async fn attribute(
    access: &mut impl ValueAccess,
    display: u32,
    value: &str,
    combo: bool,
) -> Result<(), ControlError> {
    let set = access.set(value).await;
    check(access, display)?;
    let (sent, uncertain) = match set {
        Set::Stopped => {
            return Err(ControlError::takeover(format!(
                "the user took over display {display} during set_value, and nothing was sent. Call wait_for_control to wait until they hand it back."
            )));
        }
        Set::NotSettable => {
            return Err(ControlError::failed(
                "the element's value cannot be set, and nothing was sent; focus it and type instead",
            ));
        }
        Set::Refused => (false, false),
        Set::Uncertain => (false, true),
        Set::Sent => (true, false),
    };
    // A password field reads back masked: trust `Set::Sent`, advise typing
    // only on definite `Set::Refused`, and ask to inspect on `Set::Uncertain`
    // (where a timed-out write may already have applied).
    if access.is_secure() {
        return if sent {
            Ok(())
        } else if uncertain {
            Err(ControlError::failed(
                "Accessibility reported an error or timeout while setting the password field; the password may already be set. Inspect it before retrying so it isn't typed twice",
            ))
        } else {
            Err(ControlError::failed(format!(
                "the password field refused the value {value:?}; focus it and type instead"
            )))
        };
    }
    // Some elements, static text among them, report success and keep their
    // value; others report an error and change: read it back. An app may
    // apply the value a moment after the call returns, so keep reading strictly
    // within `APPLY` (keeping one AX read in flight while checking Takeover
    // every `READ_SLICE`), and only accepting `StringRead::NoValue` (never
    // `StringRead::Unavailable` from a timeout or deadline) as unreadable.
    let deadline = access.now() + APPLY;
    let mut saw_readable = false;
    let mut shown = StringRead::Unavailable;
    loop {
        let remaining = deadline.saturating_sub(access.now());
        if remaining < MIN_READ_BUDGET {
            break;
        }
        shown = access.read_until(deadline).await;
        check(access, display)?;
        match &shown {
            StringRead::Text(now) => {
                saw_readable = true;
                if same(now, value) {
                    return Ok(());
                }
            }
            // A combo box is confirmed only once it shows the value. For other
            // elements, accept confirmed `NoValue` only when no prior poll saw
            // a readable value. `Unavailable` (timeout/deadline) NEVER succeeds.
            StringRead::NoValue if sent && !combo && !saw_readable => return Ok(()),
            StringRead::NoValue | StringRead::Unavailable => {}
        }
        let remaining = deadline.saturating_sub(access.now());
        if remaining < APPLY_POLL + MIN_READ_BUDGET {
            break;
        }
        access.pause(APPLY_POLL).await;
        check(access, display)?;
    }
    let last_text = match shown {
        StringRead::Text(text) => Some(text),
        StringRead::NoValue | StringRead::Unavailable => None,
    };
    match last_text {
        Some(shown) if same(&shown, value) => Ok(()),
        shown if sent => Err(ControlError::failed(format!(
            "set the element's value to {value:?}, but it shows {}; the app may have changed or rejected it. Inspect it before retrying",
            shown_text(shown.as_deref())
        ))),
        shown if uncertain => Err(ControlError::failed(format!(
            "Accessibility reported an error or timeout while setting the element's value to {value:?} and it shows {}; the value may already have changed. Inspect it before retrying so text isn't typed twice",
            shown_text(shown.as_deref())
        ))),
        shown => Err(ControlError::failed(format!(
            "the element refused the value {value:?} and shows {}, which may still change. Inspect it before retrying, or focus it and type instead",
            shown_text(shown.as_deref())
        ))),
    }
}

async fn combo(
    access: &mut impl ValueAccess,
    display: u32,
    value: &str,
) -> Result<(), ControlError> {
    check(access, display)?;
    let confirm = access.confirm().await;
    check(access, display)?;
    match confirm {
        Confirm::Unsupported => {
            return Err(ControlError::failed(format!(
                "set the combo box's text to {value:?}, but it has no confirm action, as a web page's combobox hasn't, so no option of its list is chosen, and many pages clear such text when focus leaves. To choose an option, press or click it in the list the combobox shows. If the field takes free text, the text is in place"
            )));
        }
        Confirm::Stopped => {
            return Err(ControlError::takeover(format!(
                "the user took over display {display} during set_value, after the combo box took its value and before it was confirmed. Call wait_for_control to wait until they hand it back."
            )));
        }
        Confirm::Refused => {
            return Err(ControlError::failed(
                "the combo box took its value but refused AXConfirm, so the app may not have committed it. No menu was opened and no click was sent. Inspect it before retrying",
            ));
        }
        Confirm::Done => {}
    }
    // The app's commit handler may reject or rewrite the text: read it
    // once the handler has had a turn.
    access.pause(Duration::from_millis(250)).await;
    check(access, display)?;
    let shown = access.read().await;
    check(access, display)?;
    if shown.as_deref() != Some(value) {
        return Err(ControlError::failed(format!(
            "the combo box confirmed {value:?}, but now shows {}; the app rejected or changed the value",
            shown_text(shown.as_deref())
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
