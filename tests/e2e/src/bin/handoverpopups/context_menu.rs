use super::{Control, Fixture, McpClient, Result, check, click, computer, json, sleep_ms, until};
use anyhow::{Context, ensure};

pub(super) fn background(
    client: &McpClient,
    id: u64,
    app: &Fixture,
    avatar: [f64; 2],
) -> Result<()> {
    let reply = computer(
        client,
        id,
        json!({"action":"right_click", "coordinate":avatar}),
    )?;
    check(
        "the inactive app received both right-button events and declined to open its menu",
        !reply.is_error
            && until(1000, || app.log().contains("right up front=0"))
            && app.log().contains("right down front=0")
            && app.title(client, id).contains("menu=0"),
        format!("{} / {}", reply.first_text(), app.log()),
    );
    Ok(())
}

pub(super) fn choose(
    stage: &Control,
    client: &McpClient,
    id: u64,
    app: &Fixture,
    avatar: [f64; 2],
    restored: impl Fn() -> bool,
) -> Result<()> {
    let window_number = regex::Regex::new(r"\[(\d+)\] window")?;
    for tool in ["computer", "act_on_element"] {
        stage.call("debugActivity", json!({ "idleMs": 9000 }))?;
        sleep_ms(1200);
        let mut args = json!({"display_id":id, "action":"right_click", "real_input":true});
        let (y, expected, phase) = if tool == "computer" {
            args["coordinate"] = json!(avatar);
            (15.0, "got=item1", "open context on down")
        } else {
            let tree = client.call(
                "get_window_state",
                json!({"display_id":id, "window_id":app.window, "image":false}),
            )?;
            let window = window_number
                .captures(tree.text())
                .context("fixture window missing from the tree")?;
            args["window_id"] = json!(app.window);
            args["element"] = json!(window[1].parse::<u64>()?);
            (75.0, "got=item3", "open context on up")
        };
        let opened = client.call(tool, args)?;
        ensure!(
            !opened.is_error
                && opened.image().is_some()
                && opened.text().contains("real_input")
                && app.state()["menuOpen"] == true
                && app.log().contains(phase)
                && app.log().contains("right up front=1"),
            "{tool} opened no held context menu: {} / {}",
            opened.first_text(),
            app.log()
        );
        let item = app.point(client, id, "menu", (90.0, y))?;
        let chosen = click(client, id, item, true)?;
        check(
            "a real left click picks the context menu item and gives the pointer and front back",
            !chosen.is_error
                && chosen.text().contains("Input route: real_input")
                && until(4000, &restored)
                && app.title(client, id).contains(expected),
            format!("{tool}: {} / {}", chosen.first_text(), app.log()),
        );
    }
    Ok(())
}

/// A menu that covers the point it opened from closes by itself. A click on
/// its item is refused, and after one screenshot the same point opens it again.
pub(super) fn reopen(
    stage: &Control,
    client: &McpClient,
    id: u64,
    app: &Fixture,
    avatar: [f64; 2],
    restored: impl Fn() -> bool,
) -> Result<()> {
    let open = || -> Result<_> {
        stage.call("debugActivity", json!({ "idleMs": 9000 }))?;
        sleep_ms(1200);
        computer(
            client,
            id,
            json!({"action":"right_click", "coordinate":avatar, "real_input":true}),
        )
    };
    let opened = open()?;
    let menu = app.state()["menuWindow"].to_string();
    ensure!(
        !opened.is_error
            && app.state()["menuOpen"] == true
            && opened.text().contains(&format!("window {menu},")),
        "the reply does not name the context menu {menu} it opened: {} / {}",
        opened.first_text(),
        app.log()
    );
    let item = app.point(client, id, "menu", (90.0, 45.0))?;
    app.close_popups();
    ensure!(
        until(4000, &restored),
        "the hold outlived its menu: {}",
        app.log()
    );
    let before = app.log();
    let stale = click(client, id, item, true)?;
    check(
        "a real click on an item of a menu that closed since the screenshot is refused, and nothing reaches the app",
        stale.is_error
            && stale.text().contains("the menu open on display")
            && stale.text().contains("closed before this click")
            && app.log() == before,
        format!("{} / {}", stale.first_text(), app.log()),
    );
    let shot = computer(client, id, json!({"action":"screenshot"}))?;
    let again = open()?;
    check(
        "after one screenshot without the menu, a real click at the same point opens it again",
        !shot.is_error && !again.is_error && app.state()["menuOpen"] == true,
        format!("{} / {}", again.first_text(), app.log()),
    );
    app.close_popups();
    ensure!(
        until(4000, &restored),
        "the hold outlived its second menu: {}",
        app.log()
    );
    // The reported menu covered the avatar, which the next step clicks.
    let clear = computer(client, id, json!({"action":"screenshot"}))?;
    ensure!(
        !clear.is_error,
        "no picture after the second menu: {}",
        clear.first_text()
    );
    Ok(())
}
