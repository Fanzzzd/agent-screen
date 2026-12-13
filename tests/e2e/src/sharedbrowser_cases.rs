use crate::{Control, Value, check, cut, json, probe, sh_lenient, sleep_ms};
use anyhow::{Context, Result};

pub use crate::sharedbrowser_queue::{
    agent_key, harness_in_front, queued, rect, request_number, user_input,
};

pub const KEY: &str = "sharedbrowser";

/// The harness's log since `from` lines in.
pub fn lines(log: &std::path::Path, from: usize) -> Vec<String> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .skip(from)
        // Each line starts with the time in ms.
        .map(|l| l.split_once(' ').map_or(l, |(_, rest)| rest).to_string())
        .collect()
}

pub fn has(lines: &[String], wanted: &str) -> bool {
    lines.iter().any(|l| l.starts_with(wanted))
}

/// The user's window lost key focus, or its page saw input.
pub fn user_touched(lines: &[String]) -> Vec<String> {
    lines
        .iter()
        .filter(|l| {
            l.starts_with("win user blur")
                || l.starts_with("win agent focus")
                || [
                    "keydown",
                    "keydown-page",
                    "input",
                    "submit",
                    "click",
                    "blur",
                    "focus",
                    "active",
                    "page-blur",
                    "escape",
                ]
                .iter()
                .any(|e| {
                    l.starts_with(&format!("pair user {e} ")) || **l == format!("pair user {e}")
                })
        })
        .cloned()
        .collect()
}

pub fn agent_window(control: &Control, id: &Value) -> Result<Option<Value>> {
    let list = control.call("listWindows", json!({ "displayId": id }))?;
    Ok(list["windows"].as_array().and_then(|w| {
        w.iter()
            .find(|w| w["app"].as_str() == Some("Electron") && w["title"] == "pair agent")
            .cloned()
    }))
}

/// The line of a labelled element in a window state's tree, and its
/// middle.
pub fn element(tree: &str, label: &str) -> Result<(String, (i64, i64))> {
    let line = tree
        .lines()
        .find(|l| l.contains(&format!("\"{label}\"")))
        .with_context(|| format!("no {label} in the tree:\n{}", cut(tree, 2000)))?;
    let at = line
        .split(" at (")
        .nth(1)
        .and_then(|rest| rest.split(')').next())
        .with_context(|| format!("no position in {line}"))?;
    let (x, y) = at.split_once(',').context("x,y")?;
    Ok((line.to_string(), (x.trim().parse()?, y.trim().parse()?)))
}

pub fn tree(control: &Control, id: &Value, window: u64) -> Result<String> {
    let state = control.call(
        "windowState",
        json!({ "sessionKey": KEY, "displayId": id, "windowId": window }),
    )?;
    Ok(state["tree"].as_str().unwrap_or_default().to_string())
}

pub fn front_app() -> String {
    sh_lenient(
        "/usr/bin/osascript",
        &[
            "-e",
            "tell application \"System Events\" to get name of first process whose frontmost is true",
        ],
    )
    .trim()
    .to_string()
}

/// An answer, or the error's text.
pub fn said(reply: &Result<Value>) -> String {
    match reply {
        Ok(v) => v.to_string(),
        Err(e) => format!("error: {e}"),
    }
}

/// Failed, naming the user's window.
pub fn names_users_window(reply: &Result<Value>) -> bool {
    reply
        .as_ref()
        .is_err_and(|e| e.to_string().contains("\"pair user\""))
}

/// The title of the window an app's accessibility calls focused: the one
/// its keys go to.
pub fn focused_window(pid: &str) -> String {
    let script = format!(
        "tell application \"System Events\"
            tell (first process whose unix id is {pid})
                try
                    set w to value of attribute \"AXFocusedWindow\"
                    if w is missing value then return \"no focused window\"
                    return name of w
                on error e
                    return \"error: \" & e
                end try
            end tell
        end tell"
    );
    sh_lenient("/usr/bin/osascript", &["-e", &script])
        .trim()
        .to_string()
}

pub fn key(control: &Control, id: &Value, keys: &str) -> Result<Value> {
    let reply = control.call(
        "key",
        json!({ "sessionKey": KEY, "displayId": id, "keys": keys }),
    );
    sleep_ms(500);
    reply
}

/// Whether the agent's page moved its focus to `field` since `from`: a
/// focus event, or the focused element as the page polls it, since a page
/// whose window isn't key may get no focus event.
fn focus_moved(log: &std::path::Path, from: usize, field: &str) -> bool {
    let seen = lines(log, from);
    has(&seen, &format!("pair agent focus {field}"))
        || has(&seen, &format!("pair agent active {field}"))
}

/// The login form beside the user's window (#110): a click picks its
/// first field, Tab and shift+Tab move focus through accessibility, text
/// goes into the field Tab reached, and Return submits the form once, or
/// fails naming the button that submits it, which a click then presses.
/// The user's window keeps its focus throughout.
pub fn form(
    control: &Control,
    id: &Value,
    window_id: u64,
    log: &std::path::Path,
    pid: &str,
) -> Result<()> {
    let at = |(x, y): (i64, i64)| json!({ "sessionKey": KEY, "displayId": id, "x": x, "y": y });
    let tree1 = tree(control, id, window_id)?;
    let (_, first) = element(&tree1, "agent first")?;
    let (_, submit) = element(&tree1, "agent submit")?;
    let user_focus = focused_window(pid);
    let from = lines(log, 0).len();
    let picked = control.call("click", at(first));
    sleep_ms(300);

    let mark = lines(log, 0).len();
    let tabbed = key(control, id, "Tab");
    let (second, _) = element(&tree(control, id, window_id)?, "agent second")?;
    check(
        "Tab moves focus from the first field to the second in the agent's window",
        picked.is_ok()
            && tabbed.is_ok()
            && focus_moved(log, mark, "second")
            && second.contains("focused"),
        format!(
            "{} | {second} | log {:?}",
            cut(&said(&tabbed), 400),
            lines(log, mark)
        ),
    );
    check(
        "the reply says Tab order is an approximation",
        tabbed
            .as_ref()
            .is_ok_and(|v| v.to_string().contains("approximation")),
        cut(&said(&tabbed), 400),
    );
    let mark = lines(log, 0).len();
    let back = key(control, id, "shift+Tab");
    let (first_line, _) = element(&tree(control, id, window_id)?, "agent first")?;
    check(
        "shift+Tab moves it back to the first field",
        back.is_ok() && focus_moved(log, mark, "first") && first_line.contains("focused"),
        format!(
            "{} | {first_line} | log {:?}",
            cut(&said(&back), 400),
            lines(log, mark)
        ),
    );
    let mark = lines(log, 0).len();
    let again = key(control, id, "Tab");
    check(
        "Tab again reaches the second field",
        again.is_ok() && focus_moved(log, mark, "second"),
        format!("{} | log {:?}", cut(&said(&again), 400), lines(log, mark)),
    );
    let now = focused_window(pid);
    let seen = lines(log, from);
    check(
        "the user's window stays focused and logs no blur",
        now == user_focus && now == "pair user" && !has(&seen, "win user blur"),
        format!("focused window {user_focus:?} → {now:?} | log {seen:?}"),
    );

    let typed = control.call(
        "type",
        json!({ "sessionKey": KEY, "displayId": id, "text": "pw" }),
    );
    sleep_ms(500);
    let (second, _) = element(&tree(control, id, window_id)?, "agent second")?;
    check(
        "type goes into the field Tab reached",
        typed.is_ok() && second.contains("value=\"pw\""),
        format!("{} | {second}", cut(&said(&typed), 400)),
    );

    let submits = |log: &std::path::Path| {
        lines(log, from)
            .iter()
            .filter(|l| l.starts_with("pair agent login-submit"))
            .count()
    };
    let returned = key(control, id, "Return");
    let after_return = submits(log);
    // Without a route, the error must name the form's submit button, and
    // the agent's click on it submits.
    let named = returned
        .as_ref()
        .is_err_and(|e| e.to_string().contains("\"agent submit\""));
    // The page shows "sent", so the click's answer is a success.
    let clicked = if returned.is_err() && named && after_return == 0 {
        let clicked = control.call("click", at(submit));
        sleep_ms(500);
        Some(clicked)
    } else {
        None
    };
    let clicked_ok = clicked
        .as_ref()
        .is_some_and(|c| c.as_ref().is_ok_and(|v| v["changed"] == true));
    let clicked = clicked.as_ref().map(said);
    let seen = lines(log, from);
    check(
        "Return in the second field submits the form once, or names its submit button, which a click submits once",
        submits(log) == 1
            && has(&seen, "pair agent login-submit [\"\",\"pw\"]")
            && (returned.is_ok() || clicked_ok),
        format!(
            "{} | click {clicked:?} | log {seen:?}",
            cut(&said(&returned), 600)
        ),
    );
    let now = focused_window(pid);
    check(
        "the user's window is still the focused one",
        now == "pair user",
        now,
    );
    Ok(())
}

/// The app's open menus, windows at the pop-up menu level, each closed at
/// once through accessibility, as the user's click would: an open menu
/// holds the user's keyboard, and a regression must not leave it so.
fn menus(pid: &str) -> usize {
    let open: Vec<Value> = probe(&["windows", pid])
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|w| w["layer"] == 101)
        .collect();
    for w in &open {
        let n = |k: &str| w[k].as_f64().unwrap_or_default();
        let (x, y) = (n("x") + n("width") / 2.0, n("y") + n("height") / 2.0);
        probe(&["cancelmenu", &x.to_string(), &y.to_string()]).ok();
    }
    open.len()
}

/// The number `get_window_state` gives the element labelled `label`.
fn number(tree: &str, label: &str) -> Result<u64> {
    let (line, _) = element(tree, label)?;
    line.trim_start()
        .strip_prefix('[')
        .and_then(|rest| rest.split(']').next())
        .and_then(|n| n.parse().ok())
        .with_context(|| format!("no number in {line}"))
}

/// The agent's select and a link its page cancels, beside the user's
/// window (#110). A select's press opens a native menu in the user's
/// front app, which takes their keyboard, so no route may press it; and a
/// press the page ignores must not come back as a success.
pub fn select_and_link(
    control: &Control,
    id: &Value,
    window_id: u64,
    log: &std::path::Path,
    pid: &str,
) -> Result<()> {
    let at = |(x, y): (i64, i64)| json!({ "sessionKey": KEY, "displayId": id, "x": x, "y": y });
    let action = |element: u64, action: &str, value: Option<&str>| {
        let mut params = json!({
            "sessionKey": KEY,
            "displayId": id,
            "windowId": window_id,
            "element": element,
            "action": action,
        });
        if let Some(value) = value {
            params["value"] = json!(value);
        }
        let reply = control.call("elementAction", params);
        sleep_ms(500);
        reply
    };
    let tree0 = tree(control, id, window_id)?;
    let (pick_line, pick) = element(&tree0, "agent pick")?;
    let pick_number = number(&tree0, "agent pick")?;
    let (_, dead) = element(&tree0, "agent dead")?;
    let near: Vec<&str> = tree0
        .lines()
        .skip_while(|l| !l.contains("\"agent pick\""))
        .take(6)
        .collect();
    crate::e2e_println!("     the select: {pick_line}; then {near:?}");
    let from = lines(log, 0).len();
    let refused_choice = |reply: &Result<Value>| {
        reply.as_ref().is_err_and(|e| {
            let e = e.to_string();
            e.contains("set_value") || e.contains("request_help")
        })
    };

    let clicked = control.call("click", at(pick));
    sleep_ms(700);
    let open = menus(pid);
    check(
        "a click on the agent's select opens no menu",
        open == 0,
        format!("{open} menus | {}", cut(&said(&clicked), 400)),
    );
    check(
        "and fails, saying nothing was chosen and naming set_value",
        refused_choice(&clicked),
        cut(&said(&clicked), 600),
    );

    let pressed = action(pick_number, "press", None);
    sleep_ms(200);
    let open = menus(pid);
    check(
        "act_on_element press on the select opens no menu and fails naming set_value",
        open == 0 && refused_choice(&pressed),
        format!("{open} menus | {}", cut(&said(&pressed), 600)),
    );

    let set = action(pick_number, "set_value", Some("Banana"));
    sleep_ms(200);
    let open = menus(pid);
    let seen = lines(log, from);
    check(
        "set_value on the select, in an app with no DevTools pipe, opens no menu and says nothing was chosen",
        open == 0 && set.is_err() && !has(&seen, "pair agent change"),
        format!("{open} menus | {} | log {seen:?}", cut(&said(&set), 600)),
    );

    let dead_number = number(&tree0, "agent dead")?;
    let shown = action(dead_number, "show_menu", None);
    sleep_ms(200);
    let open = menus(pid);
    check(
        "act_on_element show_menu beside the user's window opens no menu and says why",
        open == 0
            && shown
                .as_ref()
                .is_err_and(|e| e.to_string().contains("show_menu was not sent")),
        format!("{open} menus | {}", cut(&said(&shown), 500)),
    );

    let mark = lines(log, 0).len();
    let followed = control.call("click", at(dead));
    sleep_ms(500);
    let seen = lines(log, mark);
    check(
        "a click on a link whose page cancels it reaches the page",
        has(&seen, "pair agent dead-click"),
        format!("{} | log {seen:?}", cut(&said(&followed), 400)),
    );
    check(
        "and it succeeds, saying the press ran but nothing changed",
        followed.as_ref().is_ok_and(|v| {
            v["changed"] == false
                && v["note"]
                    .as_str()
                    .is_some_and(|n| n.contains("press ran, but nothing"))
        }),
        cut(&said(&followed), 600),
    );

    // shift+Tab from the link reaches the select; Return there must not
    // press it open.
    let back = key(control, id, "shift+Tab");
    let reached = back
        .as_ref()
        .is_ok_and(|v| v.to_string().contains("agent pick"));
    let returned = key(control, id, "Return");
    sleep_ms(200);
    let open = menus(pid);
    check(
        "Return on the select Tab reached opens no menu and fails naming set_value",
        reached && open == 0 && refused_choice(&returned),
        format!(
            "{open} menus | shift+Tab {} | Return {}",
            cut(&said(&back), 300),
            cut(&said(&returned), 600)
        ),
    );

    let seen = lines(log, from);
    let now = focused_window(pid);
    check(
        "the select chose nothing and the user's window stays focused",
        !has(&seen, "pair agent change") && now == "pair user" && !has(&seen, "win user blur"),
        format!("focused {now:?} | log {seen:?}"),
    );
    Ok(())
}

/// A page's own expander, a span with role button: a click on it beside
/// the user's window is pressed through accessibility and opens it. The
/// user's window keeps key focus. Chromium lists `AXPress` for this span,
/// so the case passes without the press for button roles that list none;
/// a GitHub expander in Dia, an `AXButton` where no `AXPress` was found, has
/// no fixture here yet.
pub fn expander(
    control: &Control,
    id: &Value,
    window_id: u64,
    log: &std::path::Path,
    pid: &str,
) -> Result<()> {
    let (line, (x, y)) = element(&tree(control, id, window_id)?, "agent expander")?;
    let mark = lines(log, 0).len();
    let clicked = control.call(
        "click",
        json!({ "sessionKey": KEY, "displayId": id, "x": x, "y": y }),
    );
    sleep_ms(500);
    let seen = lines(log, mark);
    let now = focused_window(pid);
    check(
        "a click on the page's role=button expander beside the user's window presses it open",
        clicked.is_ok() && has(&seen, "pair agent expander true"),
        format!("{line} | {} | {seen:?}", cut(&said(&clicked), 500)),
    );
    let touched = user_touched(&seen);
    check(
        "and the user's window stays focused and sees nothing",
        now == "pair user" && touched.is_empty(),
        format!("focused {now:?} | {touched:?}"),
    );
    Ok(())
}

/// When accessibility doesn't say which window of the front app has focus
/// (debugFocusUnknown), nothing posted may reach the agent's window: a
/// posted click would make it key and take the user's typing. A click on
/// a button presses it through accessibility; a click where nothing takes
/// a press is refused; the user's window keeps key focus. A drag in the
/// page needs a DevTools pipe and is never posted there, so it isn't tried.
pub fn focus_unknown(
    control: &Control,
    id: &Value,
    window_id: u64,
    log: &std::path::Path,
    pid: &str,
) -> Result<()> {
    let at = |(x, y): (i64, i64)| json!({ "sessionKey": KEY, "displayId": id, "x": x, "y": y });
    let tree0 = tree(control, id, window_id)?;
    let (_, press) = element(&tree0, "agent press")?;
    // Blank page beside the button, where nothing takes a press.
    let blank = (press.0 + 200, press.1);
    let mark = lines(log, 0).len();
    control.call("debugFocusUnknown", json!({ "on": true }))?;
    let pressed = control.call("click", at(press));
    sleep_ms(500);
    let blank_click = control.call("click", at(blank));
    sleep_ms(500);
    let act = |name: &str, action: &str| -> Result<Result<Value>> {
        let element = number(&tree(control, id, window_id)?, name)?;
        let reply = control.call(
            "elementAction",
            json!({ "sessionKey": KEY, "displayId": id, "windowId": window_id, "element": element, "action": action }),
        );
        sleep_ms(500);
        Ok(reply)
    };
    let select_pressed = act("agent pick", "press")?;
    let select_menus = menus(pid);
    let shown = act("agent dead", "show_menu")?;
    let shown_menus = menus(pid);
    control.call("debugFocusUnknown", json!({ "on": false }))?;
    let seen = lines(log, mark);
    let now = focused_window(pid);
    let took = |l: &String| {
        l.starts_with("win user blur")
            || l.starts_with("win agent focus")
            || l.starts_with("pair user")
    };
    check(
        "with the focused window unknown, nothing makes the agent's window key or touches the user's",
        now == "pair user" && !seen.iter().any(took),
        format!("focused {now:?} | log {seen:?}"),
    );
    check(
        "a click on the agent's button presses it through accessibility",
        pressed
            .as_ref()
            .is_ok_and(|v| v["route"] == "accessibility")
            && has(&seen, "pair agent click"),
        cut(&said(&pressed), 500),
    );
    let unknown = |r: &Result<Value>| {
        r.as_ref()
            .is_err_and(|e| e.to_string().contains("could not verify"))
    };
    check(
        "a click on blank page is refused, saying focus couldn't be verified",
        unknown(&blank_click),
        cut(&said(&blank_click), 500),
    );
    check(
        "act_on_element press on the select opens no menu and is refused, as the click is",
        select_menus == 0 && unknown(&select_pressed),
        format!(
            "{select_menus} menus | {}",
            cut(&said(&select_pressed), 500)
        ),
    );
    check(
        "act_on_element show_menu opens no menu and is refused",
        shown_menus == 0 && unknown(&shown),
        format!("{shown_menus} menus | {}", cut(&said(&shown), 500)),
    );
    Ok(())
}

/// The number of the line in `listing` that holds `wanted`.
fn listed(listing: &str, wanted: &str) -> Result<u64> {
    listing
        .lines()
        .find(|l| l.contains(wanted))
        .and_then(|l| l.trim_start().strip_prefix('['))
        .and_then(|rest| rest.split(']').next())
        .and_then(|n| n.parse().ok())
        .with_context(|| format!("no {wanted} in\n{}", cut(listing, 2000)))
}

/// File > Close Window from the app's menu bar, pressed from the agent's
/// window state beside the user's window (#110): a menu command acts on
/// the app's key window, the user's, so the press is refused and the
/// user's window stays open and focused.
pub fn menu_bar(
    control: &Control,
    id: &Value,
    window_id: u64,
    log: &std::path::Path,
    pid: &str,
) -> Result<()> {
    let call = |element: u64| {
        control.call(
            "elementAction",
            json!({ "sessionKey": KEY, "displayId": id, "windowId": window_id, "element": element, "action": "press" }),
        )
    };
    // With a text field focused in the agent's window, an Electron menu
    // item goes through the Input Queue instead; a press on the button
    // moves focus off the fields.
    let (_, press) = element(&tree(control, id, window_id)?, "agent press")?;
    control
        .call(
            "click",
            json!({ "sessionKey": KEY, "displayId": id, "x": press.0, "y": press.1 }),
        )
        .ok();
    sleep_ms(500);
    let file = listed(&tree(control, id, window_id)?, "menubaritem \"File\"")?;
    let menu = call(file)?;
    let close = listed(
        menu["menu"].as_str().unwrap_or_default(),
        "\"Close Window\"",
    )?;
    let mark = lines(log, 0).len();
    let pressed = call(close);
    sleep_ms(800);
    let seen = lines(log, mark);
    let now = focused_window(pid);
    check(
        "File > Close Window pressed beside the user's window is refused, naming their window",
        pressed
            .as_ref()
            .is_err_and(|e| e.to_string().contains("menu command acts on")),
        cut(&said(&pressed), 500),
    );
    check(
        "and the user's window stays open and focused",
        now == "pair user" && !has(&seen, "win user closed") && !has(&seen, "win user blur"),
        format!("focused {now:?} | log {seen:?}"),
    );
    Ok(())
}

fn median(mut ms: Vec<u128>) -> u128 {
    ms.sort_unstable();
    ms[ms.len() / 2]
}

/// What the check for a press's effect costs on a page of about 5000
/// elements: five clicks each on the counter button and the cancelled
/// link, with the check and without it (debugPressCheck), median times.
pub fn large_page(
    control: &Control,
    id: &Value,
    window_id: u64,
    log: &std::path::Path,
) -> Result<()> {
    let at = |(x, y): (i64, i64)| json!({ "sessionKey": KEY, "displayId": id, "x": x, "y": y });
    let tree0 = tree(control, id, window_id)?;
    let (_, grow) = element(&tree0, "agent grow")?;
    let (_, press) = element(&tree0, "agent press")?;
    let (_, dead) = element(&tree0, "agent dead")?;
    let mark = lines(log, 0).len();
    let grown = control.call("click", at(grow));
    sleep_ms(1500);
    check(
        "the agent's page grows by 2500 rows",
        has(&lines(log, mark), "pair agent grown 2500"),
        format!("{} | log {:?}", cut(&said(&grown), 300), lines(log, mark)),
    );
    let mut times = Vec::new();
    for on in [true, false] {
        control.call("debugPressCheck", json!({ "on": on }))?;
        for (name, point) in [("button", press), ("link", dead)] {
            let mut ms = Vec::new();
            let mut changed = Vec::new();
            for _ in 0..5 {
                let started = std::time::Instant::now();
                let reply = control.call("click", at(point));
                ms.push(started.elapsed().as_millis());
                changed.push(match &reply {
                    Ok(v) => v["changed"].to_string(),
                    Err(e) => format!("error: {}", cut(&e.to_string(), 200)),
                });
                sleep_ms(300);
            }
            crate::e2e_println!(
                "     large page, check {}: {name} median {} ms of {ms:?}, changed {changed:?}",
                if on { "on" } else { "off" },
                median(ms.clone())
            );
            times.push((on, name, changed));
        }
    }
    control.call("debugPressCheck", json!({ "on": true }))?;
    check(
        "on the large page, the button's clicks say changed true and the link's changed false",
        times.iter().all(|(on, name, changed)| {
            let wanted = match (on, *name) {
                (false, _) => "null",
                (true, "button") => "true",
                (true, _) => "false",
            };
            changed.iter().all(|c| c == wanted)
        }),
        format!("{times:?}"),
    );
    Ok(())
}
