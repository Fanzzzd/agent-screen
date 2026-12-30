use super::{Control, Fixture, McpClient, Result, check, click, json, sleep_ms};
use anyhow::ensure;

/// A card still open as the click arrives closes, or moves up under the
/// point, before the press: the click's first look finds it, and the press
/// must look again.
pub(super) fn background(
    stage: &Control,
    client: &McpClient,
    id: u64,
    app: &Fixture,
    avatar: [f64; 2],
) -> Result<()> {
    for (signal, event) in [
        ("-USR2", "move card why=signal"),
        ("-USR1", "close card why=signal"),
    ] {
        let opened = click(client, id, avatar, false)?;
        sleep_ms(300);
        ensure!(
            !opened.is_error && app.title(client, id).contains("card=1"),
            "setup: the card didn't open for the late {event:?}: {}",
            opened.first_text()
        );
        // An empty spot of the card: under it is the main window, which says
        // `got=main` when pressed. The press waits on the input thread
        // (debugPressDelay), and the card changes meanwhile.
        let spot = app.point(client, id, "card", (40.0, 120.0))?;
        let before = app.log().matches(event).count();
        stage.call("debugPressDelay", json!({ "ms": 1200 }))?;
        let pid = app.pid.to_string();
        let changer = std::thread::spawn(move || {
            sleep_ms(500);
            std::process::Command::new("/bin/kill")
                .args([signal, &pid])
                .status()
                .ok();
        });
        let asked = std::time::Instant::now();
        let late = click(client, id, spot, false);
        let took = asked.elapsed();
        changer.join().ok();
        stage.call("debugPressDelay", json!({ "ms": 0 }))?;
        let late = late?;
        sleep_ms(300);
        let title = app.title(client, id);
        let log = app.log();
        // Refused at the click's first look, it would have answered at once.
        ensure!(
            log.matches(event).count() == before + 1 && took.as_millis() >= 1000,
            "setup: no {event:?} while the press waited ({} ms): {title:?} / {}\n{log}",
            took.as_millis(),
            late.first_text()
        );
        check(
            &format!(
                "A2: a click whose pop-up changes after its first look ({event}), as the press goes out, is refused, and nothing is pressed"
            ),
            late.is_error
                && late.text().contains("closed before this click")
                && title.contains("got=none"),
            format!("{title:?} / {}", late.first_text()),
        );
        app.close_popups();
        sleep_ms(300);
    }
    Ok(())
}
