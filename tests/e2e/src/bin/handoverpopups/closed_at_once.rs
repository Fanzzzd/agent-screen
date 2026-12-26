use super::{Fixture, click};
use agent_screen_tests::{McpClient, ToolResult, check, e2e_println, sleep_ms};
use anyhow::{Result, ensure};

/// Returns the avatar it clicked.
pub(super) fn background(client: &McpClient, id: u64, popups: &Fixture) -> Result<[f64; 2]> {
    // A1. Popups is not the front app: its card closes as it opens.
    let avatar = popups.point(client, id, "avatar", (40.0, 40.0))?;
    let says = |reply: &ToolResult| {
        !reply.is_error
            && reply.text().contains("only while")
            && reply.text().contains("real_input")
    };
    let mut reply = click(client, id, avatar, false)?;
    // On a busy Mac the card can open and close between two looks.
    for _ in 0..2 {
        if says(&reply) {
            break;
        }
        e2e_println!("A1: no note, clicking again: {}", reply.first_text());
        sleep_ms(400);
        reply = click(client, id, avatar, false)?;
    }
    sleep_ms(400);
    let title = popups.title(client, id);
    let log = popups.log();
    ensure!(
        log.contains("open card") && log.contains("close card why=resign-active"),
        "setup: the background click didn't open a card the app closed at once: {title:?}\n{log}"
    );
    check(
        "A1: a background click whose pop-up the app closed at once says the app shows pop-ups only in front, and names real_input",
        says(&reply),
        format!("{title:?} / {}", reply.first_text()),
    );
    Ok(avatar)
}
