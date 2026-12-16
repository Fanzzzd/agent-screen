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
