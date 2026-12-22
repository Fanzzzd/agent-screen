use super::{
    ControlError, Duration, Engine, PopupFacts, SelectChoice, Typed, ValueAccess, check, shown_text,
};
use agent_screen_model::selection::{
    PopupKind, PopupMiss, Refusal, WebSelect, keys_for, popup_kind, popup_miss,
    popup_title_is_safe, web_select,
};

/// How long a pop-up gets to show its new item.
const SETTLE: Duration = Duration::from_secs(3);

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

fn unpiped_kind(facts: &PopupFacts) -> Result<PopupKind, ControlError> {
    match web_select(
        facts.engine,
        false,
        facts.holds_menu,
        facts.posts,
        facts.shared,
    ) {
        WebSelect::TypeAhead => Ok(PopupKind::ChromiumSelect),
        WebSelect::WaitForFront => Err(ControlError::failed(WEB_WAIT)),
        WebSelect::NotSelect => Err(ControlError::failed(format!(
            "the pop-up button lists no options, so it is a page's button that opens a menu or a custom control, not a select, and keys typed into it could reach the page's shortcuts. Nothing was sent and no menu was opened. Press or click it, then choose from what it shows, or {}",
            INSTEAD.to_lowercase()
        ))),
        WebSelect::Pipe | WebSelect::Refuse => Err(ControlError::failed(WEB_FOCUS_UNKNOWN)),
    }
}

fn page_choice_error(choice: SelectChoice, title: &str, display: u32) -> ControlError {
    match choice {
        SelectChoice::NotSelect => ControlError::failed(format!(
            "the page has no select at this element, so it is a button that opens a menu or a custom control, and typing into it could open the menu. Nothing was sent and no menu was opened. {INSTEAD}"
        )),
        SelectChoice::Elsewhere => ControlError::failed(
            "the select at the element's point shows something else than accessibility reported for the element, so nothing was chosen. Refresh get_window_state and retry",
        ),
        SelectChoice::Missing { shown, near } => {
            let near = near
                .map(|n| format!("; its option {n:?} differs in case only"))
                .unwrap_or_default();
            ControlError::failed(format!(
                "the select has no option titled {title:?}{near}, so nothing was chosen; it shows {shown:?}. Pass an option's exact title"
            ))
        }
        SelectChoice::Disabled => ControlError::failed(format!(
            "the select or its option {title:?} is disabled, so nothing was chosen"
        )),
        SelectChoice::Unknown(why) => ControlError::failed(format!(
            "the page didn't answer the choice of {title:?} ({why}), so it may or may not have run. Inspect the select before retrying"
        )),
        SelectChoice::Stopped => ControlError::takeover(format!(
            "the user took over display {display} during set_value, and nothing was sent. Call wait_for_control to wait until they hand it back."
        )),
        SelectChoice::Unpiped | SelectChoice::Already | SelectChoice::Chosen => {
            unreachable!("chosen or handled before an error is asked for")
        }
    }
}

pub(super) async fn popup(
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
            SelectChoice::Unpiped => unpiped_kind(&facts)?,
            SelectChoice::Already => return Ok(None),
            SelectChoice::Chosen => {
                return settle(access, display, title, &before, None)
                    .await
                    .map(|()| None);
            }
            refused => return Err(page_choice_error(refused, title, display)),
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
        Typed::Fronted(done) => (
            done,
            Some(
                "its app came to the front, or macOS couldn't say whether it had, so the rest of the keys could have reached the user's window",
            ),
        ),
        Typed::Unbuilt(done) => (done, Some("macOS couldn't make the next key event")),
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
            shown_text(shown.as_deref()),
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
    let started = access.now();
    let mut shown = None;
    for _ in 0..100 {
        check(access, display)?;
        shown = access.read().await;
        check(access, display)?;
        if shown.as_deref() == Some(title) {
            return Ok(());
        }
        if access.now().saturating_sub(started) >= SETTLE {
            break;
        }
        access.pause(Duration::from_millis(25)).await;
    }
    check(access, display)?;
    let Some(passed) = typed else {
        return Err(ControlError::failed(format!(
            "the page chose the option {title:?}, but accessibility shows {}. Inspect the select before retrying",
            shown_text(shown.as_deref())
        )));
    };
    let Some(shown) = shown.as_deref() else {
        return Err(ControlError::failed(format!(
            "chose {title:?} in the closed pop-up button, but accessibility shows no readable value (it showed {before:?} before).{passed} Inspect it before retrying. No menu was opened"
        )));
    };
    let why = match popup_miss(title, before, shown) {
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
