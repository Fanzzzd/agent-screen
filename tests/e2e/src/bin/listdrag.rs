//! A native app's list worked in the background: a click selects a row, a
//! drag moves a row to another place, `cmd+z` undoes the move, and a drag
//! carries a row to another window of the same app. `AppKit` ignores all of
//! these in an app that counts itself inactive, and a posted drag's session
//! ends within tens of milliseconds, so the drop must follow at once. None
//! of it may ask for the user's pointer, move it or change the front app.
//! `cmd+c` is refused, as the clipboard is the user's. The fixture writes
//! what it holds into its title: tests/e2e/tools/notelist.swift.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e listdrag
//!
//! 1 display. The fixture exits on its own within 90 s.

use std::process::ExitCode;

use agent_screen_tests::{
    Control, Point, Value, allow_on_your_screen, check, cursor, front_pid, json, kill_ours,
    note_list_app, our_binary, run_e2e, said_reply, sleep_ms, start_test_app, stop_test_app,
    window_title, within,
};
use anyhow::{Context, Result};

const KEY: &str = "listdrag";
/// The height of each window's content, five rows.
const CONTENT: i64 = 200;
const ROW: i64 = 40;

fn main() -> ExitCode {
    run_e2e(|| {
        let fixture = note_list_app()?;
        start_test_app(&[("AGENTSCREEN_LANG", "en")])?;
        let result = test(&fixture);
        kill_ours(our_binary("NoteList"));
        stop_test_app();
        result
    })
}

fn test(fixture: &std::path::Path) -> Result<()> {
    let c = Control::connect()?;
    let made = c.call(
        "createDisplay",
        json!({ "sessionKey": KEY, "title": "List drag", "width": 1100, "height": 700 }),
    )?;
    let id = made["displayId"].as_u64().context("display id")?;
    allow_on_your_screen(
        "NoteList",
        10_000,
        "the system drag session's transparent window",
    );
    let result = steps(&c, id, fixture);
    c.call("endDisplay", json!({ "sessionKey": KEY, "displayId": id }))
        .ok();
    result
}

fn steps(c: &Control, id: u64, fixture: &std::path::Path) -> Result<()> {
    let launched = c.call(
        "launchApp",
        json!({ "sessionKey": KEY, "displayId": id, "app": fixture,
                "environment": { "NOTELIST_DISPLAY": id.to_string() } }),
    )?;
    let pid = launched["pid"].as_i64().context("no pid")?;
    // Each window takes its own place 2 s after it shows.
    sleep_ms(2500);
    let listed = c.call("listWindows", json!({ "sessionKey": KEY, "displayId": id }))?;
    let window = |starts: &str| -> Result<(u64, i64, i64)> {
        let found = listed["windows"]
            .as_array()
            .and_then(|all| {
                all.iter().find(|w| {
                    w["title"]
                        .as_str()
                        .is_some_and(|title| title.starts_with(starts))
                })
            })
            .with_context(|| format!("no {starts} window: {listed}"))?;
        Ok((
            found["windowId"].as_u64().context("window id")?,
            found["x"].as_i64().context("x")?,
            found["y"].as_i64().context("y")? + found["height"].as_i64().context("height")?
                - CONTENT,
        ))
    };
    let (list, x, y) = window("NoteList")?;
    let (_, box_x, box_y) = window("Box")?;
    let row = |n: i64| (x + 60, y + ROW * n + ROW / 2);
    let shows = |what: &str| {
        within(3, || {
            window_title(c, KEY, id, list).is_ok_and(|title| title.contains(what))
        })
    };
    let drag = |from: (i64, i64), to: (i64, i64)| {
        c.call(
            "drag",
            json!({ "sessionKey": KEY, "displayId": id,
                    "fromX": from.0, "fromY": from.1, "toX": to.0, "toY": to.1 }),
        )
    };
    let key = |keys: &str| {
        c.call(
            "key",
            json!({ "sessionKey": KEY, "displayId": id, "keys": keys }),
        )
    };
    let report = |what: &str, expected: &str, reply: &Result<Value>| {
        let ok = reply.is_ok() && shows(expected);
        check(
            what,
            ok,
            format!(
                "{}; {:?}",
                said_reply(reply),
                window_title(c, KEY, id, list)
            ),
        );
    };
    let (pointer, front) = (cursor(), front_pid());

    let number = || number_of_a(c, id, list);
    let locate = |element: u64| locate(c, id, list, element);
    let a = number()?;
    let place = locate(a);
    check(
        "a row's number gives its place",
        is_at(&place, row(0)),
        said_reply(&place),
    );

    let first = names(c, id, list, pid, [row(0), row(3)])?;

    let (cx, cy) = row(1);
    let clicked = c.call(
        "click",
        json!({ "sessionKey": KEY, "displayId": id, "x": cx, "y": cy }),
    );
    report("a click selects a row", "sel=B", &clicked);

    // The gap under the last row, and the gap above the first.
    let moved = drag(row(0), (x + 60, y + ROW * 4 - 3));
    report(
        "a drag moves the first row to the end",
        "order=BCDA",
        &moved,
    );
    named_moved(c, id, list, first, row(3))?;
    let place = locate(a);
    check(
        "a number seen before the drag never gives the row's old place",
        place.is_err() || is_at(&place, row(3)),
        said_reply(&place),
    );
    let place = locate(number()?);
    check(
        "read again, it gives the new place",
        is_at(&place, row(3)),
        said_reply(&place),
    );
    let undone = key("cmd+z");
    report("cmd+z undoes the move", "order=ABCD", &undone);
    let moved = drag(row(3), (x + 60, y + 3));
    report(
        "a drag moves the last row to the start",
        "order=DABC",
        &moved,
    );

    let dropped = drag(row(2), (box_x + 160, box_y + 100));
    report(
        "a drag carries a row to the app's other window",
        "box=B",
        &dropped,
    );

    let copied = key("cmd+c");
    check(
        "cmd+c is refused, as the clipboard is the user's",
        copied
            .as_ref()
            .err()
            .is_some_and(|e| format!("{e:#}").contains("clipboard")),
        said_reply(&copied),
    );
    undisturbed(pointer, front, pid);
    Ok(())
}

/// The number of row A's name, once names were tried on rows and a menu.
fn names(c: &Control, id: u64, list: u64, pid: i64, rows: [(i64, i64); 2]) -> Result<u64> {
    let first = named_first(c, id, list, rows[0])?;
    named_reversed(c, id, list, first, pid, rows)?;
    named_menu(c, id, list);
    named(&find(c, id, list, "A")?)
}

/// A row's face says nothing of what it holds, only a name in it does.
fn named_first(c: &Control, id: u64, list: u64, at: (i64, i64)) -> Result<u64> {
    let first = named(&find(c, id, list, "A")?)?;
    let place = locate(c, id, list, first);
    check(
        "a name in a row gives the row's place",
        is_at(&place, at),
        said_reply(&place),
    );
    let none = find(c, id, list, "Z");
    check(
        "a name nothing has is refused",
        none.as_ref()
            .is_err_and(|e| format!("{e:#}").contains("nothing in the window is named")),
        said_reply(&none),
    );
    Ok(first)
}

/// The app puts other rows under the same elements, with no input sent and
/// the title unchanged: only the name tells.
fn named_reversed(
    c: &Control,
    id: u64,
    list: u64,
    first: u64,
    pid: i64,
    [top, bottom]: [(i64, i64); 2],
) -> Result<()> {
    let reverse = || -> Result<()> {
        let pid = pid.to_string();
        let sent = std::process::Command::new("kill")
            .args(["-USR1", &pid])
            .status()?;
        anyhow::ensure!(sent.success(), "kill -USR1 {pid}");
        Ok(())
    };
    let a_at = |at| {
        within(3, || {
            find(c, id, list, "A")
                .and_then(|found| named(&found))
                .is_ok_and(|n| is_at(&locate(c, id, list, n), at))
        })
    };
    let title = window_title(c, KEY, id, list)?;
    reverse()?;
    check(
        "the name finds the row where the app put it",
        a_at(bottom),
        "",
    );
    let place = locate(c, id, list, first);
    let same = window_title(c, KEY, id, list)? == title;
    check(
        "the number a name got is refused once its row holds another name",
        same && place.is_err(),
        format!("title unchanged: {same}; {}", said_reply(&place)),
    );
    reverse()?;
    check("the rows are back", a_at(top), "");
    Ok(())
}

fn named_menu(c: &Control, id: u64, list: u64) {
    let found = c.call(
        "windowState",
        json!({ "sessionKey": KEY, "displayId": id, "windowId": list, "find": "Edit" }),
    );
    let items = found.and_then(|found| {
        c.call(
            "elementAction",
            json!({ "sessionKey": KEY, "displayId": id, "windowId": list,
                    "element": named(&found)?, "action": "press" }),
        )
    });
    check(
        "a menu title found by its name lists its items",
        items
            .as_ref()
            .is_ok_and(|items| items.to_string().contains("Undo")),
        said_reply(&items),
    );
}

fn named_moved(c: &Control, id: u64, list: u64, before: u64, at: (i64, i64)) -> Result<()> {
    let place = locate(c, id, list, before);
    check(
        "the number a name got before never gives another row's place",
        place.is_err() || is_at(&place, at),
        said_reply(&place),
    );
    let place = locate(c, id, list, named(&find(c, id, list, "A")?)?);
    check(
        "the name gives the row's new place",
        is_at(&place, at),
        said_reply(&place),
    );
    Ok(())
}

/// Asks for the row that `name` is in, as `operate` does for a drag.
fn find(c: &Control, id: u64, window: u64, name: &str) -> Result<Value> {
    c.call(
        "windowState",
        json!({ "sessionKey": KEY, "displayId": id, "windowId": window,
                "find": name, "row": true }),
    )
}

fn named(found: &Value) -> Result<u64> {
    found["element"].as_u64().context("no number")
}

fn undisturbed(pointer: Point, front: Option<i32>, pid: i64) {
    let now = cursor();
    check(
        "the pointer stayed where it was",
        (now.x - pointer.x).abs() < 1.0 && (now.y - pointer.y).abs() < 1.0,
        format!("{pointer:?} -> {now:?}"),
    );
    check(
        "the front app stayed in front",
        front_pid() == front && front.map(i64::from) != Some(pid),
        format!("{front:?} -> {:?}", front_pid()),
    );
}

/// The number of row A in the window's tree.
fn number_of_a(c: &Control, id: u64, window: u64) -> Result<u64> {
    let state = c.call(
        "windowState",
        json!({ "sessionKey": KEY, "displayId": id, "windowId": window, "image": false }),
    )?;
    let tree = state["tree"].as_str().context("tree")?;
    let line = tree.lines().find(|line| line.contains("\"A\""));
    let line = line.with_context(|| format!("no row A: {tree}"))?;
    let number = line.split(['[', ']']).nth(1).context("number")?;
    number.parse().context("number")
}

/// Where the app says a numbered element is, as `operate` asks for a drag.
fn locate(c: &Control, id: u64, window: u64, element: u64) -> Result<Value> {
    c.call(
        "elementAction",
        json!({ "sessionKey": KEY, "displayId": id, "windowId": window,
                "element": element, "action": "locate" }),
    )
}

fn is_at(reply: &Result<Value>, (_, y): (i64, i64)) -> bool {
    let at = reply.as_ref().ok().and_then(|r| r["at"][1].as_f64());
    at.is_some_and(|at| (at - f64::from(i32::try_from(y).unwrap_or(0))).abs() < 15.0)
}
