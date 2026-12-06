//! set_value's steps, by the control's role (#79). A closed pop-up button
//! takes its item's title as type-ahead; a web page's select in a Chromium
//! app with a DevTools pipe (ADR 0010) is chosen through the pipe instead,
//! with no item in between, and one without the pipe takes type-ahead
//! while posted keys reach the agent's window only. A combo box takes AXValue, then AXConfirm;
//! anything else takes AXValue. No step opens a menu: an open menu takes
//! the user's keyboard (ADR 0001). Each step checks for a Takeover first,
//! and so does the job that sends it, so nothing more goes out once the
//! user has the display. Tests stand in for the AX and input calls; they
//! say nothing about which apps honor them.

use super::server::ControlError;
use agent_screen_model::devtools::Engine;
use agent_screen_model::selection::{
    PopupKind, PopupMiss, Refusal, ValueRoute, WebSelect, keys_for, popup_kind, popup_miss,
    popup_title_is_safe, value_route, web_select,
};
use std::time::{Duration, Instant};

/// What became of an AXValue write.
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

/// What became of AXConfirm.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Confirm {
    /// The element has no AXConfirm action, as a web page's combobox.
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

/// The AX and input calls set_value makes. The jobs behind `set`,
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
    async fn read_until(&mut self, deadline: Duration) -> crate::mac::ax::StringRead;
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

#[allow(clippy::too_many_arguments)]
pub(super) fn inserted_read(
    before: &crate::mac::ax::StringRead,
    before_selection: Option<(usize, usize)>,
    value: &str,
    secure: bool,
    write_confirmed: bool,
    mut read: impl FnMut(Duration) -> crate::mac::ax::StringRead,
    mut pause: impl FnMut(Duration),
    elapsed: impl Fn() -> Duration,
    stopped: impl Fn() -> bool,
) -> InsertOutcome {
    use crate::mac::ax::StringRead;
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
    let needle = if value.trim().is_empty() {
        value
    } else {
        value.trim()
    };
    let expected_replacement = match (before_text, before_selection) {
        (Some(b), Some((start, len))) => replace_utf16_range(b, start, len, value),
        _ => None,
    };
    let expected_replacement_norm = expected_replacement.as_deref().map(normalize_newlines);
    let is_identity_replacement = before_selection.is_some_and(|(_, len)| len > 0)
        && before_text.is_some_and(|b| {
            expected_replacement.as_deref() == Some(b)
                || expected_replacement_norm.as_deref() == Some(normalize_newlines(b).as_str())
        });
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
                    Some(b) => {
                        // When replacing a known non-empty pre-write selection,
                        // require exact (or newline-normalized) match against
                        // the expected replacement so an unrelated concurrent
                        // edit like `"old abc"` -> `"new abc abc"` cannot spoof
                        // `Applied`. Only fall back to occurrence-count increase
                        // when no non-empty replacement target is known.
                        let matches_replacement = expected_replacement
                            .as_deref()
                            .is_some_and(|exp| text.as_str() == exp)
                            || expected_replacement_norm
                                .as_deref()
                                .is_some_and(|exp| normalize_newlines(text) == exp);
                        if expected_replacement.is_some() {
                            if is_identity_replacement {
                                // Replacing a non-empty selection with identical
                                // text leaves `AXValue == before`; accept when
                                // the write was positively confirmed instead of
                                // returning `Unchanged` and advising retyping.
                                write_confirmed && matches_replacement
                            } else {
                                !matched_before && matches_replacement
                            }
                        } else {
                            !matched_before
                                && text.matches(needle).count() > b.matches(needle).count()
                        }
                    }
                    None if before_unavailable => {
                        // Baseline read timed out or errored: we cannot rule
                        // out that `needle` was already present before a
                        // no-op write, so never claim Applied.
                        false
                    }
                    None => write_confirmed && !value.trim().is_empty() && text.contains(needle),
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
#[allow(clippy::too_many_arguments)]
pub(super) fn inserted(
    before: Option<&str>,
    value: &str,
    secure: bool,
    write_confirmed: bool,
    read: impl FnMut(Duration) -> crate::mac::ax::StringRead,
    pause: impl FnMut(Duration),
    elapsed: impl Fn() -> Duration,
    stopped: impl Fn() -> bool,
) -> InsertOutcome {
    let baseline = match before {
        Some(s) => crate::mac::ax::StringRead::Text(s.to_string()),
        None => crate::mac::ax::StringRead::NoValue,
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
fn shown_text(shown: &Option<String>) -> String {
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
            combo(access, display, value).await.map(|_| None)
        }
        ValueRoute::Attribute => attribute(access, display, value, false).await.map(|_| None),
    }
}

/// How long a pop-up gets to show its new item, and a combo its value.
const SETTLE: Duration = Duration::from_secs(3);
/// How long `attribute` waits for an app to show a value it took: Chromium
/// applies `AXValue` a turn later.
const APPLY: Duration = Duration::from_millis(1200);
const APPLY_POLL: Duration = Duration::from_millis(40);

/// What an agent can do about a pop-up Agent Screen won't type into.
const INSTEAD: &str = "Call request_help for the user to choose it";

/// Why no key went to the pop-up, for the agent.
fn refusal_message(refusal: &Refusal, title: &str) -> String {
    let why = match refusal {
        Refusal::Kind => "Agent Screen types only into an AppKit app's pop-up button or a Chromium page's select, where a typed letter can't open the menu, and this one is a control of another toolkit, such as Qt, Java or Flutter, or one accessibility couldn't describe. An open menu would take the user's keyboard".to_string(),
        Refusal::Space { keys } => format!(
            "{title:?} holds a space, and a space can press the button and open its menu, so Agent Screen never types one. It would type only {keys:?}, the part before the space, if that alone reached {title:?}, but the pop-up doesn't list its items without opening, so that can't be told"
        ),
    };
    format!("{why}. Nothing was sent and no menu was opened. {INSTEAD}")
}

/// What a select in a page of another engine than Chromium gets.
fn web_refusal() -> String {
    "Agent Screen chooses a web page's select through the private DevTools pipe of a Chromium app that launch_app started, or by typing the option's title into the closed select of a Chromium app, and this page is in neither. A key typed into this select could open its menu, which would take the user's keyboard, so nothing was sent and no menu was opened. Open the page in a Chromium browser with launch_app, or call request_help for the user to choose it. If neither will do, a click on the select opens its menu, and its items show in get_window_state while it is open, but it closes at the user's next click or key".to_string()
}

/// What a Chromium page's select without the pipe gets while posted keys
/// could reach the user's window of the app.
const WEB_WAIT: &str = "the app is the user's front app with their window focused, and keys typed into the select would reach that window, so nothing was sent and no menu was opened. Call set_value again once the user switches to another app, or call request_help for the user to choose it";

/// What a Chromium page's select without the pipe gets when accessibility
/// couldn't say which window of the app has focus.
const WEB_FOCUS_UNKNOWN: &str = "the app is the user's front app, and Accessibility could not verify which of its windows has focus, so keys typed into the select could reach the user's window. Nothing was sent and no menu was opened. Retry after a moment, or call request_help for the user to choose it";

/// What type-ahead with `keys` may have chosen on the way, for the agent:
/// a native app runs the pop-up's action for each item the pop-up shows,
/// and a page's select fires `change` for each option it shows. Empty when
/// a single key goes straight to the item.
fn passed_note(keys: &str, kind: PopupKind) -> String {
    if keys.chars().count() <= 1 {
        return String::new();
    }
    match kind {
        PopupKind::ChromiumSelect => " Type-ahead may have shown other options on the way, and the page may have got a change event for each.".to_string(),
        PopupKind::AppKit | PopupKind::Other => " Type-ahead may have shown other items on the way, and the app may have run the pop-up's action for each.".to_string(),
    }
}

async fn popup(
    access: &mut impl ValueAccess,
    display: u32,
    title: &str,
) -> Result<Option<String>, ControlError> {
    if !popup_title_is_safe(title) {
        return Err(ControlError::invalid(
            "a pop-up button takes the exact full title of one of its items, nonempty, without leading whitespace, control characters or function-key characters. Nothing was sent",
        ));
    }
    check(access, display)?;
    let shown = access.read().await;
    check(access, display)?;
    if shown.as_deref() == Some(title) {
        return Ok(None);
    }
    let before = shown.clone().unwrap_or_default();
    let facts = access.popup_facts().await;
    check(access, display)?;
    let kind = if facts.in_web_page == Some(true) {
        if facts.engine != Some(Engine::Chromium) {
            return Err(ControlError::failed(web_refusal()));
        }
        match access.choose_in_page(title, &before).await {
            // No pipe, or a frame from another site: Chromium searches a
            // closed select by its typed letters without opening it (#219).
            PageChoice::Unpiped => {
                match web_select(
                    facts.engine,
                    false,
                    facts.holds_menu,
                    facts.posts,
                    facts.shared,
                ) {
                    WebSelect::TypeAhead => PopupKind::ChromiumSelect,
                    WebSelect::WaitForFront => {
                        return Err(ControlError::failed(WEB_WAIT));
                    }
                    WebSelect::NotSelect => {
                        return Err(ControlError::failed(format!(
                            "the pop-up button lists no options, so it is a page's button that opens a menu or a custom control, not a select, and keys typed into it could reach the page's shortcuts. Nothing was sent and no menu was opened. Press or click it, then choose from what it shows, or {}",
                            INSTEAD.to_lowercase()
                        )));
                    }
                    WebSelect::Pipe | WebSelect::Refuse => {
                        return Err(ControlError::failed(WEB_FOCUS_UNKNOWN));
                    }
                }
            }
            PageChoice::NotSelect => {
                return Err(ControlError::failed(format!(
                    "the page has no select at this element, so it is a button that opens a menu or a custom control, and typing into it could open the menu. Nothing was sent and no menu was opened. {INSTEAD}"
                )));
            }
            PageChoice::Already => return Ok(None),
            PageChoice::Chosen => {
                return settle(access, display, title, &before, None)
                    .await
                    .map(|_| None);
            }
            PageChoice::Elsewhere => {
                return Err(ControlError::failed(
                    "the select at the element's point shows something else than accessibility reported for the element, so nothing was chosen. Refresh get_window_state and retry",
                ));
            }
            PageChoice::Missing { shown, near } => {
                let near = near
                    .map(|n| format!("; its option {n:?} differs in case only"))
                    .unwrap_or_default();
                return Err(ControlError::failed(format!(
                    "the select has no option titled {title:?}{near}, so nothing was chosen; it shows {shown:?}. Pass an option's exact title"
                )));
            }
            PageChoice::Disabled => {
                return Err(ControlError::failed(format!(
                    "the select or its option {title:?} is disabled, so nothing was chosen"
                )));
            }
            PageChoice::Unknown(why) => {
                return Err(ControlError::failed(format!(
                    "the page didn't answer the choice of {title:?} ({why}), so it may or may not have run. Inspect the select before retrying"
                )));
            }
            PageChoice::Stopped => {
                return Err(ControlError::takeover(format!(
                    "the user took over display {display} during set_value, and nothing was sent. Call wait_for_control to wait until they hand it back."
                )));
            }
        }
    } else {
        popup_kind(facts.in_web_page, facts.engine, facts.cocoa)
    };
    let keys = keys_for(title, kind)
        .map_err(|refusal| ControlError::failed(refusal_message(&refusal, title)))?;
    if shown.is_none() {
        return Err(ControlError::failed(
            "accessibility didn't say what the pop-up button shows, so Agent Screen can't tell where type-ahead would go. Nothing was sent and no menu was opened. Refresh get_window_state and retry, or call request_help",
        ));
    }
    let passed = passed_note(&keys, kind);
    let typed = access.type_popup(&keys).await;
    let total = keys.chars().count();
    let (done, why) = match typed {
        Typed::All => {
            settle(access, display, title, &before, Some(&passed)).await?;
            let note = passed.trim();
            return Ok((!note.is_empty()).then(|| note.to_string()));
        }
        Typed::NotSent(error) => return Err(error),
        Typed::Stopped(done) => (done, None),
        Typed::Interrupted(done) => (
            done,
            Some(
                "another window or control of its app took key focus, as an action that focuses the next field does, or its window left the display; the rest of the keys were not sent",
            ),
        ),
        Typed::Slow(done) => (
            done,
            Some("the next key would have gone out too late to continue the search"),
        ),
    };
    let shown = if done > 0 {
        let shown = access.read().await;
        let sent: String = keys.chars().take(done).collect();
        format!(
            " It now shows {}.{}",
            shown_text(&shown),
            passed_note(&sent, kind)
        )
    } else {
        String::new()
    };
    match why {
        None => Err(ControlError::takeover(format!(
            "the user took over display {display} after {done} of {total} keys {keys:?} went to the closed pop-up button, and nothing more was sent.{shown} Call wait_for_control to wait until they hand it back."
        ))),
        Some(why) => Err(ControlError::failed(format!(
            "typed {done} of {total} keys {keys:?} into the closed pop-up button, then stopped: {why}.{shown} Inspect it before retrying. No menu was opened"
        ))),
    }
}

/// Wait for the pop-up to show `title`, which the page chose (`typed`
/// None) or was typed into it (`typed` is what may have been chosen on
/// the way); if it doesn't, say why. A hung app gets `SETTLE` in all.
async fn settle(
    access: &mut impl ValueAccess,
    display: u32,
    title: &str,
    before: &str,
    typed: Option<&str>,
) -> Result<(), ControlError> {
    let deadline = Instant::now() + SETTLE;
    let mut shown = String::new();
    for _ in 0..100 {
        check(access, display)?;
        shown = access.read().await.unwrap_or_default();
        check(access, display)?;
        if shown == title {
            return Ok(());
        }
        if Instant::now() >= deadline {
            break;
        }
        access.pause(Duration::from_millis(25)).await;
    }
    check(access, display)?;
    let Some(passed) = typed else {
        return Err(ControlError::failed(format!(
            "the page chose the option {title:?}, but accessibility shows {shown:?}. Inspect the select before retrying"
        )));
    };
    let why = match popup_miss(title, before, &shown) {
        PopupMiss::Case => format!(
            "titles must match exactly, case included: call set_value again with {shown:?}"
        ),
        PopupMiss::Unchanged => format!(
            "no item's title starts with {title:?}, or the app ignored the keys. Pass an item's exact title"
        ),
        PopupMiss::EarlierItem => format!(
            "{shown:?} starts with the same text and comes first, and type-ahead stops at the first such item, so it can't reach {title:?} here. {INSTEAD}"
        ),
        PopupMiss::Other => "type-ahead chose another item. Pass an item's exact title, or call request_help for the user to choose it".to_string(),
    };
    Err(ControlError::failed(format!(
        "chose {title:?} in the closed pop-up button, but it shows {shown:?} (it showed {before:?} before): {why}.{passed} No menu was opened"
    )))
}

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
    use crate::mac::ax::StringRead;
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
            shown_text(&shown)
        ))),
        shown if uncertain => Err(ControlError::failed(format!(
            "Accessibility reported an error or timeout while setting the element's value to {value:?} and it shows {}; the value may already have changed. Inspect it before retrying so text isn't typed twice",
            shown_text(&shown)
        ))),
        shown => Err(ControlError::failed(format!(
            "the element refused the value {value:?} and shows {}, which may still change. Inspect it before retrying, or focus it and type instead",
            shown_text(&shown)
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
    // once the handler has had a turn. A hung app gets `SETTLE` in all.
    access.pause(Duration::from_millis(250)).await;
    check(access, display)?;
    let shown = access.read().await;
    check(access, display)?;
    if shown.as_deref() != Some(value) {
        return Err(ControlError::failed(format!(
            "the combo box confirmed {value:?}, but now shows {}; the app rejected or changed the value",
            shown_text(&shown)
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    /// Stands in for the element and the display's input. `stop_at` names
    /// the step during which the user takes over.
    struct Fake {
        role: Option<&'static str>,
        set: Set,
        confirm: Confirm,
        reads: VecDeque<Option<&'static str>>,
        stop_at: Option<&'static str>,
        stopped: bool,
        secure: bool,
        clock: Duration,
        read_cost: Duration,
        hop_delay: Duration,
        read_budgets: Vec<Duration>,
        pauses: Vec<Duration>,
        facts: PopupFacts,
        page: PageChoice,
        typed: Option<Typed>,
        keys: Option<String>,
        trace: Vec<&'static str>,
    }

    impl Fake {
        fn new(role: &'static str) -> Self {
            Fake {
                role: Some(role),
                set: Set::Sent,
                confirm: Confirm::Done,
                reads: VecDeque::from([Some("Cherry")]),
                stop_at: None,
                stopped: false,
                secure: false,
                clock: Duration::ZERO,
                read_cost: Duration::ZERO,
                hop_delay: Duration::ZERO,
                read_budgets: Vec::new(),
                pauses: Vec::new(),
                facts: PopupFacts {
                    in_web_page: Some(false),
                    engine: Some(Engine::WebKit),
                    cocoa: Some(true),
                    posts: true,
                    shared: false,
                    holds_menu: false,
                },
                page: PageChoice::Unpiped,
                typed: None,
                keys: None,
                trace: Vec::new(),
            }
        }

        fn step(&mut self, name: &'static str) {
            self.trace.push(name);
            if self.stop_at == Some(name) {
                self.stopped = true;
            }
        }
    }

    impl ValueAccess for Fake {
        async fn role(&mut self) -> Option<String> {
            self.step("role");
            self.role.map(Into::into)
        }
        fn stopped(&self) -> bool {
            self.stopped
        }
        async fn popup_facts(&mut self) -> PopupFacts {
            self.step("facts");
            self.facts.clone()
        }
        async fn choose_in_page(&mut self, _: &str, _: &str) -> PageChoice {
            self.step("pipe");
            if self.stopped {
                return PageChoice::Stopped;
            }
            self.page.clone()
        }
        async fn type_popup(&mut self, keys: &str) -> Typed {
            self.step("type");
            self.keys = Some(keys.into());
            self.typed.take().unwrap_or(Typed::All)
        }
        async fn set(&mut self, _: &str) -> Set {
            self.step("set");
            let set = self.set;
            unless_stopped(|| self.stopped, || set).unwrap_or(Set::Stopped)
        }
        async fn read(&mut self) -> Option<String> {
            self.step("read");
            self.clock += self.read_cost;
            let next = self.reads.pop_front().flatten();
            // The last answer holds.
            if self.reads.is_empty() {
                self.reads.push_back(next);
            }
            next.map(Into::into)
        }
        async fn read_until(&mut self, deadline: Duration) -> crate::mac::ax::StringRead {
            use crate::mac::ax::StringRead;
            self.step("read");
            // Simulate scheduling delay BEFORE the worker computes remaining budget.
            self.clock += self.hop_delay;
            let remaining = deadline.saturating_sub(self.clock);
            if remaining < MIN_READ_BUDGET {
                return StringRead::Unavailable;
            }
            // Keep one AX read in flight up to the FULL remaining budget (so a
            // 150 ms read completes on attempt #1 instead of restarting every
            // 100 ms), while checking Takeover at `READ_SLICE` (100 ms) steps.
            self.read_budgets.push(remaining);
            let target_spent = self.read_cost.min(remaining);
            let mut waited = Duration::ZERO;
            while waited < target_spent {
                let chunk = READ_SLICE.min(target_spent - waited);
                self.clock += chunk;
                waited += chunk;
                if self.stopped && waited < target_spent {
                    return StringRead::Unavailable;
                }
            }
            let next = self.reads.pop_front().flatten();
            // The last answer holds.
            if self.reads.is_empty() {
                self.reads.push_back(next);
            }
            if self.read_cost > remaining {
                // Simulated AX messaging timeout at the remaining budget.
                return StringRead::Unavailable;
            }
            match next {
                Some(s) => StringRead::Text(s.into()),
                None => StringRead::NoValue,
            }
        }
        async fn confirm(&mut self) -> Confirm {
            self.step("confirm");
            let confirm = self.confirm;
            unless_stopped(|| self.stopped, || confirm).unwrap_or(Confirm::Stopped)
        }
        async fn pause(&mut self, duration: Duration) {
            self.step("pause");
            self.clock += duration;
            self.pauses.push(duration);
        }
        fn now(&self) -> Duration {
            self.clock
        }
        fn is_secure(&self) -> bool {
            self.secure
        }
    }

    fn run(fake: &mut Fake, value: &str) -> Result<Option<String>, ControlError> {
        futures::executor::block_on(set_value(fake, 1, value))
    }

    /// A native pop-up that shows Apple, then `after`.
    fn popup(after: &'static str) -> Fake {
        let mut fake = Fake::new("AXPopUpButton");
        fake.reads = VecDeque::from([Some("Apple"), Some(after)]);
        fake
    }

    /// A Chromium page's select that shows Apple, then `after`.
    fn select(after: &'static str) -> Fake {
        let mut fake = popup(after);
        fake.facts = PopupFacts {
            in_web_page: Some(true),
            engine: Some(Engine::Chromium),
            cocoa: Some(false),
            posts: true,
            shared: false,
            holds_menu: true,
        };
        fake
    }

    #[test]
    fn a_popup_is_chosen_by_typing_and_read_back() {
        let mut fake = popup("Cherry");
        run(&mut fake, "Cherry").unwrap();
        assert_eq!(fake.trace, ["role", "read", "facts", "type", "read"]);
    }

    #[test]
    fn a_native_choice_says_the_app_may_have_acted_on_items_on_the_way() {
        let mut fake = popup("Cherry");
        let note = run(&mut fake, "Cherry").unwrap().unwrap_or_default();
        assert!(note.contains("pop-up's action"), "{note}");
        let mut fake = popup("Banana");
        let error = run(&mut fake, "Cherry").unwrap_err();
        assert!(
            error.message.contains("pop-up's action"),
            "{}",
            error.message
        );
    }

    #[test]
    fn a_pop_up_of_another_toolkit_gets_no_key() {
        for cocoa in [Some(false), None] {
            let mut fake = popup("Cherry");
            fake.facts.cocoa = cocoa;
            assert!(
                run(&mut fake, "Cherry")
                    .unwrap_err()
                    .message
                    .contains("another toolkit")
            );
            assert!(!fake.trace.contains(&"type"));
        }
    }

    #[test]
    fn a_popup_that_shows_the_title_gets_no_key() {
        let mut fake = Fake::new("AXPopUpButton");
        fake.reads = VecDeque::from([Some("1")]);
        run(&mut fake, "1").unwrap();
        assert_eq!(fake.trace, ["role", "read"]);
    }

    #[test]
    fn a_popup_never_gets_an_axvalue_write() {
        let mut fake = popup("Banana");
        let error = run(&mut fake, "Cherry").unwrap_err();
        assert!(
            error.message.contains("shows \"Banana\""),
            "{}",
            error.message
        );
        assert!(!fake.trace.contains(&"set"));
    }

    #[test]
    fn a_popup_title_must_match_exactly() {
        let mut fake = popup("Banana");
        let error = run(&mut fake, "banana").unwrap_err();
        assert!(error.message.contains("case included"), "{}", error.message);
    }

    #[test]
    fn a_native_title_with_a_space_is_refused_before_any_key() {
        let mut fake = popup("Dragon fruit");
        let error = run(&mut fake, "Dragon fruit").unwrap_err();
        assert!(
            error.message.contains("never types one"),
            "{}",
            error.message
        );
        assert!(error.message.contains("Nothing was sent"));
        assert!(!fake.trace.contains(&"type"));
    }

    #[test]
    fn an_unknown_page_or_shown_value_gets_no_key() {
        let mut fake = popup("Cherry");
        fake.facts.in_web_page = None;
        assert!(
            run(&mut fake, "Cherry")
                .unwrap_err()
                .message
                .contains("another toolkit")
        );
        assert!(!fake.trace.contains(&"type"));
        let mut fake = popup("Cherry");
        fake.reads = VecDeque::from([None, Some("Cherry")]);
        let error = run(&mut fake, "Cherry").unwrap_err();
        assert!(
            error.message.contains("didn't say what"),
            "{}",
            error.message
        );
        assert!(!fake.trace.contains(&"type"));
    }

    #[test]
    fn an_unpiped_chromium_select_is_chosen_by_typing_and_read_back() {
        let mut fake = select("Preview");
        let note = run(&mut fake, "Preview").unwrap().unwrap_or_default();
        assert_eq!(fake.keys.as_deref(), Some("Preview"));
        assert_eq!(
            fake.trace,
            ["role", "read", "facts", "pipe", "type", "read"]
        );
        // Each option shown on the way fires the page's change event.
        assert!(note.contains("change event"), "{note}");
    }

    #[test]
    fn an_unpiped_chromium_select_beside_the_users_window_gets_no_key() {
        let mut fake = select("Preview");
        fake.facts.posts = false;
        fake.facts.shared = true;
        let error = run(&mut fake, "Preview").unwrap_err();
        assert!(
            error.message.contains("set_value again"),
            "{}",
            error.message
        );
        // No focus-then-type advice: type goes to the last field a click
        // picked, not to the select.
        assert!(
            !error.message.contains("computer type"),
            "{}",
            error.message
        );
        assert!(!fake.trace.contains(&"type"));
        // Focus unknown and no window of the user's: refused too.
        let mut fake = select("Preview");
        fake.facts.posts = false;
        let error = run(&mut fake, "Preview").unwrap_err();
        assert!(
            error.message.contains("could not verify"),
            "{}",
            error.message
        );
        assert!(!fake.trace.contains(&"type"));
    }

    #[test]
    fn an_unpiped_chromium_pop_up_button_without_options_gets_no_key() {
        let mut fake = select("Preview");
        fake.facts.holds_menu = false;
        let error = run(&mut fake, "Preview").unwrap_err();
        assert!(error.message.contains("not a select"), "{}", error.message);
        assert!(!fake.trace.contains(&"type"));
    }

    #[test]
    fn an_unpiped_chromium_select_never_gets_a_space() {
        let mut fake = select("Dragon fruit");
        let error = run(&mut fake, "Dragon fruit").unwrap_err();
        assert!(
            error.message.contains("never types one"),
            "{}",
            error.message
        );
        assert!(!fake.trace.contains(&"type"));
    }

    #[test]
    fn a_select_of_another_engine_gets_no_key() {
        let mut fake = select("Cherry");
        fake.facts.engine = Some(Engine::WebKit);
        let error = run(&mut fake, "Cherry").unwrap_err();
        assert!(error.message.contains("in neither"), "{}", error.message);
        assert!(!fake.trace.contains(&"pipe"));
        assert!(!fake.trace.contains(&"type"));
    }

    #[test]
    fn a_reachable_page_without_a_select_there_gets_no_key() {
        let mut fake = select("Cherry");
        fake.page = PageChoice::NotSelect;
        let error = run(&mut fake, "Cherry").unwrap_err();
        assert!(error.message.contains("no select"), "{}", error.message);
        assert!(!fake.trace.contains(&"type"));
    }

    #[test]
    fn a_web_select_with_a_pipe_is_chosen_without_typing() {
        let mut fake = select("Cherry");
        fake.page = PageChoice::Chosen;
        run(&mut fake, "Cherry").unwrap();
        assert_eq!(fake.trace, ["role", "read", "facts", "pipe", "read"]);
    }

    #[test]
    fn a_pipe_that_finds_another_select_chooses_nothing() {
        let mut fake = select("Cherry");
        fake.page = PageChoice::Elsewhere;
        assert!(run(&mut fake, "Cherry").is_err());
        assert!(!fake.trace.contains(&"type"));
    }

    #[test]
    fn a_web_select_without_the_option_says_so() {
        let mut fake = select("Apple");
        fake.page = PageChoice::Missing {
            shown: "Apple".into(),
            near: Some("Cherry".into()),
        };
        let error = run(&mut fake, "cherry").unwrap_err();
        assert!(
            error.message.contains("differs in case only"),
            "{}",
            error.message
        );
    }

    #[test]
    fn an_unanswered_pipe_is_not_retried_by_typing() {
        let mut fake = select("Apple");
        fake.page = PageChoice::Unknown("no answer".into());
        let error = run(&mut fake, "Cherry").unwrap_err();
        assert!(error.message.contains("may or may not have run"));
        assert!(!fake.trace.contains(&"type"));
    }

    #[test]
    fn a_repeated_key_may_be_typed_into_a_native_popup() {
        let mut fake = popup("11");
        run(&mut fake, "11").unwrap();
    }

    #[test]
    fn a_takeover_during_the_role_lookup_sends_nothing() {
        for role in ["AXPopUpButton", "AXComboBox", "AXTextField"] {
            let mut fake = Fake::new(role);
            fake.stop_at = Some("role");
            assert_eq!(run(&mut fake, "Cherry").unwrap_err().code, "takeover");
            assert_eq!(fake.trace, ["role"]);
        }
    }

    #[test]
    fn a_takeover_before_the_pipe_sends_nothing() {
        let mut fake = select("Cherry");
        fake.page = PageChoice::Chosen;
        fake.stop_at = Some("facts");
        assert_eq!(run(&mut fake, "Cherry").unwrap_err().code, "takeover");
        assert!(!fake.trace.contains(&"pipe"));
    }

    #[test]
    fn a_takeover_mid_title_says_what_the_popup_shows() {
        let mut fake = popup("Banana");
        fake.typed = Some(Typed::Stopped(2));
        let error = run(&mut fake, "Cherry").unwrap_err();
        assert_eq!(error.code, "takeover");
        assert!(error.message.contains("after 2 of 6"), "{}", error.message);
        assert!(
            error.message.contains("now shows \"Banana\""),
            "{}",
            error.message
        );
    }

    #[test]
    fn a_focus_move_mid_title_fails_and_says_what_it_shows() {
        let mut fake = popup("Banana");
        fake.typed = Some(Typed::Interrupted(1));
        let error = run(&mut fake, "Blueberry").unwrap_err();
        assert!(
            error.message.contains("took key focus"),
            "{}",
            error.message
        );
        assert!(
            error.message.contains("now shows \"Banana\""),
            "{}",
            error.message
        );
    }

    #[test]
    fn a_late_key_stops_the_title_and_says_what_it_shows() {
        let mut fake = popup("Dra");
        fake.typed = Some(Typed::Slow(3));
        let error = run(&mut fake, "Dragon").unwrap_err();
        assert!(error.message.contains("too late"), "{}", error.message);
        assert!(
            error.message.contains("now shows \"Dra\""),
            "{}",
            error.message
        );
    }

    #[test]
    fn a_takeover_while_the_popup_settles_stops_the_wait() {
        let mut fake = popup("Banana");
        fake.stop_at = Some("pause");
        assert_eq!(run(&mut fake, "Cherry").unwrap_err().code, "takeover");
        assert_eq!(
            fake.trace,
            ["role", "read", "facts", "type", "read", "pause"]
        );
    }

    #[test]
    fn a_hung_popup_gets_a_bounded_wait() {
        let mut fake = popup("Apple");
        run(&mut fake, "Kiwi").unwrap_err();
        assert!(fake.trace.iter().filter(|s| **s == "read").count() <= 101);
    }

    #[test]
    fn an_unsafe_popup_title_sends_nothing() {
        for title in ["", " Cherry", "Cherry\n", "\u{f701}"] {
            let mut fake = Fake::new("AXPopUpButton");
            assert_eq!(run(&mut fake, title).unwrap_err().code, "invalid");
            assert_eq!(fake.trace, ["role"]);
        }
    }

    #[test]
    fn a_combo_is_set_read_confirmed_and_read_again() {
        let mut fake = Fake::new("AXComboBox");
        run(&mut fake, "Cherry").unwrap();
        assert_eq!(
            fake.trace,
            ["role", "set", "read", "confirm", "pause", "read"]
        );
    }

    #[test]
    fn a_combo_that_did_not_take_the_value_is_not_confirmed() {
        for shown in [None, Some("Apple")] {
            let mut fake = Fake::new("AXComboBox");
            fake.reads = VecDeque::from([shown]);
            assert!(run(&mut fake, "Cherry").is_err());
            assert!(!fake.trace.contains(&"confirm"));
        }
    }

    #[test]
    fn a_rejected_combo_commit_names_what_it_shows() {
        let mut fake = Fake::new("AXComboBox");
        fake.reads = VecDeque::from([Some("Cherry"), Some("Blue")]);
        let error = run(&mut fake, "Cherry").unwrap_err();
        assert!(error.message.contains("Blue"), "{}", error.message);
    }

    #[test]
    fn a_combo_without_axconfirm_says_no_option_is_chosen() {
        let mut fake = Fake::new("AXComboBox");
        fake.confirm = Confirm::Unsupported;
        let error = run(&mut fake, "Cherry").unwrap_err();
        assert!(error.message.contains("no option of its list is chosen"));
        assert_eq!(fake.trace, ["role", "set", "read", "confirm"]);
    }

    #[test]
    fn a_refused_confirm_says_the_value_may_not_be_committed() {
        let mut fake = Fake::new("AXComboBox");
        fake.confirm = Confirm::Refused;
        let error = run(&mut fake, "Cherry").unwrap_err();
        assert!(error.message.contains("may not have committed"));
        assert!(!fake.trace.contains(&"pause"));
    }

    #[test]
    fn a_takeover_during_the_write_stops_the_combo_before_axconfirm() {
        let mut fake = Fake::new("AXComboBox");
        fake.stop_at = Some("set");
        assert_eq!(run(&mut fake, "Cherry").unwrap_err().code, "takeover");
        assert_eq!(fake.trace, ["role", "set"]);
    }

    #[test]
    fn a_takeover_inside_the_confirm_job_sends_no_axconfirm() {
        let mut fake = Fake::new("AXComboBox");
        fake.stop_at = Some("confirm");
        let error = run(&mut fake, "Cherry").unwrap_err();
        assert_eq!(error.code, "takeover");
        assert!(!fake.trace.contains(&"pause"));
    }

    #[test]
    fn a_value_that_landed_despite_an_error_is_a_success() {
        let mut fake = Fake::new("AXTextField");
        fake.set = Set::Refused;
        run(&mut fake, "Cherry").unwrap();
    }

    #[test]
    fn a_refused_value_that_did_not_land_says_it_may_still_change() {
        let mut fake = Fake::new("AXTextField");
        fake.set = Set::Refused;
        fake.reads = VecDeque::from([Some("")]);
        let error = run(&mut fake, "Cherry").unwrap_err();
        assert!(
            error.message.contains("may still change"),
            "{}",
            error.message
        );
    }

    #[test]
    fn a_field_that_cannot_be_set_is_left_alone() {
        let mut fake = Fake::new("AXStaticText");
        fake.set = Set::NotSettable;
        let error = run(&mut fake, "Cherry").unwrap_err();
        assert!(error.message.contains("nothing was sent"));
        assert_eq!(fake.trace, ["role", "set"]);
    }

    #[test]
    fn an_unreadable_field_counts_as_set() {
        let mut fake = Fake::new("AXTextArea");
        fake.reads = VecDeque::from([None]);
        run(&mut fake, "Cherry").unwrap();
    }

    #[test]
    fn a_stop_after_the_check_keeps_the_job_from_acting() {
        let stopped = std::cell::Cell::new(false);
        let acted = std::cell::Cell::new(false);
        stopped.set(true);
        assert!(unless_stopped(|| stopped.get(), || acted.set(true)).is_none());
        assert!(!acted.get());
    }

    fn field(reads: &[Option<&'static str>]) -> Fake {
        let mut fake = Fake::new("AXTextField");
        fake.reads = reads.iter().copied().collect();
        fake
    }

    fn reads(fake: &Fake) -> usize {
        fake.trace.iter().filter(|s| **s == "read").count()
    }

    #[test]
    fn a_value_the_app_applies_late_is_waited_for() {
        let mut fake = field(&[Some("old"), Some("old"), Some("new")]);
        run(&mut fake, "new").unwrap();
        assert_eq!(reads(&fake), 3);
    }

    #[test]
    fn a_value_shown_at_once_is_read_once() {
        let mut fake = field(&[Some("new")]);
        run(&mut fake, "new").unwrap();
        assert_eq!(fake.trace, ["role", "set", "read"]);
    }

    #[test]
    fn a_takeover_during_the_wait_ends_it() {
        let mut fake = field(&[Some("old")]);
        fake.stop_at = Some("pause");
        let error = run(&mut fake, "new").unwrap_err();
        assert!(error.message.contains("took over"), "{}", error.message);
        assert_eq!(reads(&fake), 1);
    }

    #[test]
    fn a_password_field_trusts_sent_and_fails_on_refused_without_mask_match() {
        let mut fake = field(&[Some("\u{2022}\u{2022}\u{2022}\u{2022}")]);
        fake.role = Some("AXTextField"); // e.g. web input with AXSecureTextField subrole
        fake.secure = true;
        run(&mut fake, "hunter2").unwrap();
        assert_eq!(reads(&fake), 0);

        // Even if the requested value equals the old mask, `Set::Refused` must fail.
        let mut fake = field(&[Some("\u{2022}\u{2022}\u{2022}\u{2022}")]);
        fake.secure = true;
        fake.set = Set::Refused;
        let err = run(&mut fake, "\u{2022}\u{2022}\u{2022}\u{2022}").unwrap_err();
        assert!(err.message.contains("refused"), "{}", err.message);
        assert_eq!(reads(&fake), 0);
    }

    #[test]
    fn a_takeover_during_a_matching_read_still_reports_takeover() {
        let mut fake = field(&[Some("new")]);
        fake.stop_at = Some("read");
        let err = run(&mut fake, "new").unwrap_err();
        assert!(err.message.contains("took over"), "{}", err.message);
    }

    #[test]
    fn a_timeout_none_after_an_observed_mismatch_never_succeeds() {
        let mut fake = field(&[Some("old"), None]);
        let err = run(&mut fake, "new").unwrap_err();
        assert!(err.message.contains("no readable value"), "{}", err.message);
    }

    #[test]
    fn slow_ax_reads_stay_strictly_within_set_value_budget() {
        // A 150 ms AX read (slower than READ_SLICE 100 ms) stays in flight and
        // succeeds on attempt #1 instead of timing out every 100 ms!
        let mut fake = field(&[Some("new")]);
        fake.read_cost = Duration::from_millis(150);
        run(&mut fake, "new").unwrap();
        assert_eq!(reads(&fake), 1);
        assert_eq!(fake.clock, Duration::from_millis(150));
        assert_eq!(fake.read_budgets, vec![APPLY]);

        // 550 ms reads that never change stay strictly within APPLY (1200 ms)
        // and pass the full remaining budget to each in-flight read.
        let mut fake = field(&[Some("old")]);
        fake.read_cost = Duration::from_millis(550);
        let err = run(&mut fake, "new").unwrap_err();
        assert!(err.message.contains("no readable value"), "{}", err.message);
        assert_eq!(reads(&fake), 3);
        assert!(
            fake.clock <= APPLY,
            "elapsed {:?} > {:?}",
            fake.clock,
            APPLY
        );
        assert_eq!(
            fake.read_budgets,
            vec![
                Duration::from_millis(1200),
                Duration::from_millis(610),
                Duration::from_millis(20),
            ]
        );
        assert!(fake.read_budgets.iter().all(|&b| b >= MIN_READ_BUDGET));

        // Takeover during a 550 ms hung read STILL interrupts within ONE
        // READ_SLICE (100 ms), NOT the full 1200 ms settle budget.
        let mut fake = field(&[Some("old")]);
        fake.read_cost = Duration::from_millis(550);
        fake.stop_at = Some("read");
        let err = run(&mut fake, "new").unwrap_err();
        assert!(err.message.contains("took over"), "{}", err.message);
        assert_eq!(reads(&fake), 1);
        assert_eq!(fake.clock, READ_SLICE);

        // First-read timeout / timer expiry (Unavailable) MUST fail even though
        // `sent == true` and no readable value was ever seen.
        let mut fake = field(&[Some("old")]);
        fake.hop_delay = APPLY;
        let err = run(&mut fake, "new").unwrap_err();
        assert!(err.message.contains("no readable value"), "{}", err.message);
        assert!(fake.read_budgets.is_empty());
    }

    #[test]
    fn a_plain_field_that_never_changes_fails_after_the_wait() {
        let mut fake = field(&[Some("old")]);
        let error = run(&mut fake, "new").unwrap_err();
        assert!(error.message.contains("shows \"old\""), "{}", error.message);
        assert!(reads(&fake) > 2);
    }

    #[test]
    fn a_refused_value_that_lands_late_is_accepted() {
        let mut fake = field(&[Some("old"), Some("new")]);
        fake.set = Set::Refused;
        run(&mut fake, "new").unwrap();
        let mut fake = field(&[Some("old")]);
        fake.set = Set::Refused;
        let error = run(&mut fake, "new").unwrap_err();
        assert!(error.message.contains("refused"), "{}", error.message);
    }

    /// `inserted` over a field that shows `reads` in turn, the last one for
    /// good; `stop_on_read` triggers Takeover during that 1-based read.
    fn insert_sim(
        before: Option<&str>,
        value: &str,
        secure: bool,
        reads: &[Option<&str>],
        read_cost: Duration,
        stop_after_pauses: usize,
        stop_during_read: Option<usize>,
    ) -> (InsertOutcome, usize, Duration, Vec<Duration>) {
        insert_sim_write(
            before,
            value,
            secure,
            true,
            reads,
            read_cost,
            stop_after_pauses,
            stop_during_read,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_sim_write(
        before: Option<&str>,
        value: &str,
        secure: bool,
        write_confirmed: bool,
        reads: &[Option<&str>],
        read_cost: Duration,
        stop_after_pauses: usize,
        stop_during_read: Option<usize>,
    ) -> (InsertOutcome, usize, Duration, Vec<Duration>) {
        use crate::mac::ax::StringRead;
        let clock = std::cell::Cell::new(Duration::ZERO);
        let pauses = std::cell::Cell::new(0usize);
        let at = std::cell::Cell::new(0usize);
        let stopped_flag = std::cell::Cell::new(false);
        let budgets = std::cell::RefCell::new(Vec::new());
        let outcome = inserted(
            before,
            value,
            secure,
            write_confirmed,
            |budget| {
                budgets.borrow_mut().push(budget);
                let i = at.get();
                at.set(i + 1);
                let target_spent = read_cost.min(budget);
                if stop_during_read == Some(i + 1) {
                    stopped_flag.set(true);
                    // Takeover interrupts an in-flight read within READ_SLICE.
                    clock.set(clock.get() + target_spent.min(READ_SLICE));
                    return StringRead::Unavailable;
                }
                clock.set(clock.get() + target_spent);
                if read_cost > budget {
                    return StringRead::Unavailable;
                }
                match reads.get(i).or(reads.last()).copied().flatten() {
                    Some(s) => StringRead::Text(s.into()),
                    None => StringRead::NoValue,
                }
            },
            |wait| {
                clock.set(clock.get() + wait);
                pauses.set(pauses.get() + 1);
                if pauses.get() >= stop_after_pauses {
                    stopped_flag.set(true);
                }
            },
            || clock.get(),
            || stopped_flag.get(),
        );
        (outcome, at.get(), clock.get(), budgets.into_inner())
    }

    #[test]
    fn inserted_text_shown_late_is_confirmed() {
        let (out, reads, _, _) = insert_sim(
            Some("a"),
            "b",
            false,
            &[Some("a"), Some("a"), Some("ab")],
            Duration::ZERO,
            usize::MAX,
            None,
        );
        assert_eq!(out, InsertOutcome::Applied);
        assert_eq!(reads, 3);
    }

    #[test]
    fn inserted_text_in_a_password_field_is_trusted() {
        let (out, reads, _, _) = insert_sim(
            Some(""),
            "pw",
            true,
            &[Some("\u{2022}\u{2022}")],
            Duration::ZERO,
            usize::MAX,
            None,
        );
        assert_eq!(out, InsertOutcome::Applied);
        assert_eq!(reads, 0);
    }

    #[test]
    fn inserted_text_that_never_shows_fails_within_budget() {
        let (out, reads, elapsed, budgets) = insert_sim(
            Some("a"),
            "b",
            false,
            &[Some("a")],
            Duration::ZERO,
            usize::MAX,
            None,
        );
        assert_eq!(out, InsertOutcome::Unchanged);
        assert!(
            elapsed <= INSERT_BUDGET,
            "elapsed {elapsed:?} > {INSERT_BUDGET:?}"
        );
        assert_eq!(reads, 20);
        assert!(budgets.iter().all(|&b| b >= MIN_READ_BUDGET));

        // A 150 ms AX read (slower than READ_SLICE 100 ms) stays in flight and
        // confirms the write on attempt #1 instead of timing out every 100 ms.
        let (out, reads, elapsed, budgets) = insert_sim(
            Some("a"),
            "b",
            false,
            &[Some("ab")],
            Duration::from_millis(150),
            usize::MAX,
            None,
        );
        assert_eq!(out, InsertOutcome::Applied);
        assert_eq!(reads, 1);
        assert_eq!(elapsed, Duration::from_millis(150));
        assert_eq!(budgets, vec![INSERT_BUDGET]);

        // Slow AX reads (350 ms each): read 1 uses 350 ms (budget 600 ms),
        // pause 30 ms (380 ms), read 2 gets remaining budget 220 ms and times
        // out at 600 ms -> returns TimedOut (NEVER Applied even when before == None,
        // and NEVER Unchanged telling the agent to type duplicate text).
        let (out, reads, elapsed, budgets) = insert_sim(
            None,
            "b",
            false,
            &[Some("a")],
            Duration::from_millis(350),
            usize::MAX,
            None,
        );
        assert_eq!(out, InsertOutcome::TimedOut);
        assert_eq!(elapsed, INSERT_BUDGET);
        assert_eq!(reads, 2);
        assert_eq!(
            budgets,
            vec![Duration::from_millis(600), Duration::from_millis(220)]
        );

        // Takeover during a 350 ms hung read stops within one READ_SLICE (100 ms).
        let (out, reads, elapsed, _) = insert_sim(
            Some("a"),
            "b",
            false,
            &[Some("a")],
            Duration::from_millis(350),
            usize::MAX,
            Some(1),
        );
        assert_eq!(out, InsertOutcome::Stopped);
        assert_eq!(reads, 1);
        assert_eq!(elapsed, READ_SLICE);

        // App transforms inserted text (e.g. capitalizing "hello" -> "Hello"):
        // must return ChangedOther (NOT Unchanged) so caller inspects instead
        // of typing duplicate text.
        let (out, _, _, _) = insert_sim(
            Some(""),
            "hello",
            false,
            &[Some("Hello")],
            Duration::ZERO,
            usize::MAX,
            None,
        );
        assert_eq!(out, InsertOutcome::ChangedOther);

        // When `before` was unreadable and readback sees text without an exact
        // substring match, return ChangedOther (cannot prove unchanged).
        let (out, _, _, _) = insert_sim(
            None,
            "hello",
            false,
            &[Some("Hello")],
            Duration::ZERO,
            usize::MAX,
            None,
        );
        assert_eq!(out, InsertOutcome::ChangedOther);
    }

    #[test]
    fn insert_none_only_succeeds_when_never_readable() {
        // Truly unreadable element (before = None, read = None) -> Applied.
        assert_eq!(
            insert_sim(None, "b", false, &[None], Duration::ZERO, usize::MAX, None).0,
            InsertOutcome::Applied
        );
        // Empty input -> Applied.
        assert_eq!(
            insert_sim(
                None,
                "",
                false,
                &[Some("a")],
                Duration::ZERO,
                usize::MAX,
                None
            )
            .0,
            InsertOutcome::Applied
        );
        // Readable before (`Some("a")`), then `NoValue` -> value disappeared so
        // we cannot prove it stayed unchanged; must NOT return Applied or
        // Unchanged (do not advise retyping).
        assert_eq!(
            insert_sim(
                Some("a"),
                "b",
                false,
                &[None],
                Duration::ZERO,
                usize::MAX,
                None
            )
            .0,
            InsertOutcome::ChangedOther
        );
        // Uncertain write (`write_confirmed = false`): secure, empty, and
        // unreadable (`None`) MUST NOT return Applied!
        assert_eq!(
            insert_sim_write(
                Some(""),
                "pw",
                true,
                false,
                &[None],
                Duration::ZERO,
                usize::MAX,
                None
            )
            .0,
            InsertOutcome::WriteUncertain
        );
        assert_eq!(
            insert_sim_write(
                Some("a"),
                "",
                false,
                false,
                &[Some("a")],
                Duration::ZERO,
                usize::MAX,
                None
            )
            .0,
            InsertOutcome::WriteUncertain
        );
        assert_eq!(
            insert_sim_write(
                None,
                "b",
                false,
                false,
                &[None],
                Duration::ZERO,
                usize::MAX,
                None
            )
            .0,
            InsertOutcome::WriteUncertain
        );
        // Uncertain write whose readback positively confirms the inserted text -> Applied!
        assert_eq!(
            insert_sim_write(
                Some("a"),
                "b",
                false,
                false,
                &[Some("ab")],
                Duration::ZERO,
                usize::MAX,
                None
            )
            .0,
            InsertOutcome::Applied
        );
        // Uncertain whitespace-only insert must NOT match an unrelated edit.
        assert_eq!(
            insert_sim_write(
                Some("hi"),
                "   ",
                false,
                false,
                &[Some("hi!")],
                Duration::ZERO,
                usize::MAX,
                None
            )
            .0,
            InsertOutcome::ChangedOther
        );
        // Uncertain insert whose text already existed must NOT match an unrelated edit.
        assert_eq!(
            insert_sim_write(
                Some("hello world"),
                "world",
                false,
                false,
                &[Some("hello world!")],
                Duration::ZERO,
                usize::MAX,
                None
            )
            .0,
            InsertOutcome::ChangedOther
        );
        // Uncertain insert with unreadable `before` must NOT report Applied.
        assert_eq!(
            insert_sim_write(
                None,
                "world",
                false,
                false,
                &[Some("hello world")],
                Duration::ZERO,
                usize::MAX,
                None
            )
            .0,
            InsertOutcome::WriteUncertain
        );
        // Confirmed whitespace-only insert with unreadable `before` cannot prove
        // an occurrence increase on `NoValue` or arbitrary matching text.
        assert_eq!(
            insert_sim(
                None,
                "   ",
                false,
                &[None],
                Duration::ZERO,
                usize::MAX,
                None
            )
            .0,
            InsertOutcome::ChangedOther
        );
        assert_eq!(
            insert_sim(
                None,
                "   ",
                false,
                &[Some("hi   ")],
                Duration::ZERO,
                usize::MAX,
                None
            )
            .0,
            InsertOutcome::ChangedOther
        );
        // Confirmed whitespace-only insert into a secure field cannot verify
        // an occurrence increase against masked/absent readback.
        assert_eq!(
            insert_sim(
                Some("\u{2022}"),
                "   ",
                true,
                &[None],
                Duration::ZERO,
                usize::MAX,
                None
            )
            .0,
            InsertOutcome::WriteUncertain
        );
        // Confirmed insert whose text already existed must NOT report Applied
        // on an unrelated edit; it reports Applied only when occurrences increase.
        assert_eq!(
            insert_sim(
                Some("hello world"),
                "world",
                false,
                &[Some("hello world!")],
                Duration::ZERO,
                usize::MAX,
                None
            )
            .0,
            InsertOutcome::ChangedOther
        );
        assert_eq!(
            insert_sim(
                Some("hello world"),
                "world",
                false,
                &[Some("hello world world")],
                Duration::ZERO,
                usize::MAX,
                None
            )
            .0,
            InsertOutcome::Applied
        );
        // Baseline read timeout (`StringRead::Unavailable`) must NEVER treat
        // preexisting text or `NoValue` on readback as `Applied`.
        let clock = std::cell::Cell::new(Duration::ZERO);
        let out_unavail_text = inserted_read(
            &crate::mac::ax::StringRead::Unavailable,
            None,
            "world",
            false,
            true,
            |_| crate::mac::ax::StringRead::Text("hello world".into()),
            |d| clock.set(clock.get() + d),
            || clock.get(),
            || false,
        );
        assert_eq!(out_unavail_text, InsertOutcome::ChangedOther);
        let clock = std::cell::Cell::new(Duration::ZERO);
        let out_unavail_novalue = inserted_read(
            &crate::mac::ax::StringRead::Unavailable,
            None,
            "world",
            false,
            true,
            |_| crate::mac::ax::StringRead::NoValue,
            |d| clock.set(clock.get() + d),
            || clock.get(),
            || false,
        );
        assert_eq!(out_unavail_novalue, InsertOutcome::ChangedOther);
        // Replacing selected `"old abc"` with `"abc"` preserves the occurrence
        // count (1 -> 1) yet matches the exact selected-range replacement.
        let clock = std::cell::Cell::new(Duration::ZERO);
        let out_replace_same_count = inserted_read(
            &crate::mac::ax::StringRead::Text("old abc".into()),
            Some((0, 7)),
            "abc",
            false,
            true,
            |_| crate::mac::ax::StringRead::Text("abc".into()),
            |d| clock.set(clock.get() + d),
            || clock.get(),
            || false,
        );
        assert_eq!(out_replace_same_count, InsertOutcome::Applied);
        // Unrelated edit `"old abc"` -> `"new abc"` with selection `(0, 7)`
        // does not match expected `"abc"` and must NOT report Applied.
        let clock = std::cell::Cell::new(Duration::ZERO);
        let out_unrelated_replace = inserted_read(
            &crate::mac::ax::StringRead::Text("old abc".into()),
            Some((0, 7)),
            "abc",
            false,
            true,
            |_| crate::mac::ax::StringRead::Text("new abc".into()),
            |d| clock.set(clock.get() + d),
            || clock.get(),
            || false,
        );
        assert_eq!(out_unrelated_replace, InsertOutcome::ChangedOther);
        // Unrelated edit `"old abc"` -> `"new abc abc"` with all of `"old abc"`
        // selected increases `abc` count from 1 to 2, yet does NOT match
        // expected replacement `"abc"` and must NOT report Applied (even after
        // an uncertain write).
        let clock = std::cell::Cell::new(Duration::ZERO);
        let out_unrelated_higher_count = inserted_read(
            &crate::mac::ax::StringRead::Text("old abc".into()),
            Some((0, 7)),
            "abc",
            false,
            false,
            |_| crate::mac::ax::StringRead::Text("new abc abc".into()),
            |d| clock.set(clock.get() + d),
            || clock.get(),
            || false,
        );
        assert_eq!(out_unrelated_higher_count, InsertOutcome::ChangedOther);
        // Known caret `(0, 0)` in `"old"` inserting `"abc"` expects `"abcold"`,
        // so unrelated readback `"old abc"` must NOT report Applied.
        let clock = std::cell::Cell::new(Duration::ZERO);
        let out_caret_mismatch = inserted_read(
            &crate::mac::ax::StringRead::Text("old".into()),
            Some((0, 0)),
            "abc",
            false,
            true,
            |_| crate::mac::ax::StringRead::Text("old abc".into()),
            |d| clock.set(clock.get() + d),
            || clock.get(),
            || false,
        );
        assert_eq!(out_caret_mismatch, InsertOutcome::ChangedOther);
        // Known caret `(0, 0)` in `"old"` inserting `"abc"` -> `"abcold"` succeeds.
        let clock = std::cell::Cell::new(Duration::ZERO);
        let out_caret_match = inserted_read(
            &crate::mac::ax::StringRead::Text("old".into()),
            Some((0, 0)),
            "abc",
            false,
            true,
            |_| crate::mac::ax::StringRead::Text("abcold".into()),
            |d| clock.set(clock.get() + d),
            || clock.get(),
            || false,
        );
        assert_eq!(out_caret_match, InsertOutcome::Applied);
        // Replacing selected `"abc"` `(0, 3)` with identical `"abc"`:
        // confirmed write reports `Applied` (never `Unchanged` advising retype),
        // uncertain write reports `WriteUncertain` (never `Unchanged` or `Applied`).
        let clock = std::cell::Cell::new(Duration::ZERO);
        let out_identity_confirmed = inserted_read(
            &crate::mac::ax::StringRead::Text("abc".into()),
            Some((0, 3)),
            "abc",
            false,
            true,
            |_| crate::mac::ax::StringRead::Text("abc".into()),
            |d| clock.set(clock.get() + d),
            || clock.get(),
            || false,
        );
        assert_eq!(out_identity_confirmed, InsertOutcome::Applied);
        let clock = std::cell::Cell::new(Duration::ZERO);
        let out_identity_uncertain = inserted_read(
            &crate::mac::ax::StringRead::Text("abc".into()),
            Some((0, 3)),
            "abc",
            false,
            false,
            |_| crate::mac::ax::StringRead::Text("abc".into()),
            |d| clock.set(clock.get() + d),
            || clock.get(),
            || false,
        );
        assert_eq!(out_identity_uncertain, InsertOutcome::WriteUncertain);
        // Budget exhausted before any read runs (even when `before` is None)
        // must return TimedOut, NEVER Unchanged recommending retyping.
        let out_no_read = inserted(
            None,
            "hello",
            false,
            true,
            |_| panic!("must not read when budget exhausted"),
            |_| {},
            || INSERT_BUDGET,
            || false,
        );
        assert_eq!(out_no_read, InsertOutcome::TimedOut);
        // Uncertain password `set_value` fails with inspect guidance, never advising typing again.
        let mut fake = field(&[Some("\u{2022}")]);
        fake.secure = true;
        fake.set = Set::Uncertain;
        let err = run(&mut fake, "secret").unwrap_err();
        assert!(err.message.contains("Inspect"), "{}", err.message);
        assert!(!err.message.contains("type instead"), "{}", err.message);
    }

    #[test]
    fn takeover_during_pause_or_matching_read_stops_insert() {
        let (out, reads, _, _) =
            insert_sim(Some("a"), "b", false, &[Some("a")], Duration::ZERO, 1, None);
        assert_eq!(out, InsertOutcome::Stopped);
        assert_eq!(reads, 1);

        // Takeover occurring during a matching read must report Stopped, not Applied.
        let (out, reads, _, _) = insert_sim(
            Some("a"),
            "b",
            false,
            &[Some("ab")],
            Duration::ZERO,
            usize::MAX,
            Some(1),
        );
        assert_eq!(out, InsertOutcome::Stopped);
        assert_eq!(reads, 1);
    }
}
