use super::*;

/// An update that waits, and a user who pressed Restart Anyway with
/// `accepted` agents' displays up, for whom the feed is being read.
fn reading_the_feed_for(accepted: usize) -> u64 {
    *CHANNEL.lock() = Some(Channel::Stable);
    set_agents_using(accepted);
    debug_ready("0.0.2".into());
    let turn = next_turn();
    PEEK.set(Some((turn, By::User { agents: accepted })));
    turn
}

#[test]
fn a_display_opened_while_the_feed_is_read_stops_the_restart() {
    let turn = reading_the_feed_for(1);
    set_agents_using(2);
    peeked(turn, Channel::Stable, None);
    assert_eq!(debug_installs(), 0, "nobody agreed to end the second");
    assert_eq!(pending().as_deref(), Some("0.0.2"), "it goes on waiting");

    // Warned of both, the user presses it again.
    let turn = reading_the_feed_for(2);
    peeked(turn, Channel::Stable, None);
    assert_eq!(debug_installs(), 1);
    assert_eq!(pending(), None);
}

const PLAYS_INSTALLER: &str = "AGENTSCREEN_TEST_PLAYS_INSTALLER";

/// What `frozen_installer` runs. Nothing in a test run of its own.
#[test]
fn plays_an_installer() {
    if std::env::var_os(PLAYS_INSTALLER).is_some() {
        std::thread::sleep(Duration::from_secs(60));
    }
}

/// A process that looks like Sparkle's installer for `bundle_id` and is
/// frozen, so that it takes no message and no SIGTERM. macOS ends a copy of
/// a program of its own, so this copies the test's.
fn frozen_installer(dir: &std::path::Path, bundle_id: &str) -> std::process::Child {
    let program = dir.join("Autoupdate");
    fs_err::copy(std::env::current_exe().unwrap(), &program).unwrap();
    let child = std::process::Command::new(program)
        .args([bundle_id, "plays_an_installer"])
        .env(PLAYS_INSTALLER, "1")
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    // SAFETY: `kill` touches no memory, and the pid is this test's child.
    let frozen = unsafe { libc::kill(child.id().cast_signed(), libc::SIGSTOP) };
    assert_eq!(frozen, 0);
    child
}

#[test]
fn a_quit_ends_an_installer_that_does_not_respond() {
    use agent_screen_model::update::QUIT_WAIT;
    let (dir, other_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let bundle_id = format!("app.agentscreen.test{}", std::process::id());
    let mut child = frozen_installer(dir.path(), &bundle_id);
    let mut other = frozen_installer(other_dir.path(), "com.example.other");
    let installer = installer::Installer {
        bundle_id,
        bundle: dir.path().into(),
    };
    assert_eq!(installer.pids(), [child.id().cast_signed()]);

    let start = std::time::Instant::now();
    assert!(installer::wait_until_gone(Some(&installer)));
    assert!(start.elapsed() >= QUIT_WAIT, "it gets time to exit itself");
    assert!(!child.wait().unwrap().success());
    assert_eq!(other.try_wait().unwrap(), None, "another app's stays");
    other.kill().unwrap();
    other.wait().unwrap();

    assert!(installer::wait_until_gone(Some(&installer)), "none runs");
    assert!(installer::wait_until_gone(None));
}
