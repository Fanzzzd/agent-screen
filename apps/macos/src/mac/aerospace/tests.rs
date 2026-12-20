use super::*;

#[test]
fn finds_agent_displays_in_ignored_monitors() {
    assert!(ignores_agent_displays(
        "ignored-monitors = ['^Agent Screen']\n"
    ));
    assert!(ignores_agent_displays(
        "ignored-monitors = [\n  'dummy',\n  \"agent screen\",\n]\n"
    ));
    assert!(!ignores_agent_displays("ignored-monitors = ['dummy']\n"));
    assert!(!ignores_agent_displays(
        "# ignored-monitors = ['^Agent Screen']\n"
    ));
    assert!(!ignores_agent_displays("gaps.inner.horizontal = 8\n"));
}

fn layout(rows: &[(&str, &str, bool)], focused: &str) -> Layout {
    let mut l = Layout {
        focused: Some(focused.to_string()),
        ..Layout::default()
    };
    for (w, m, shown) in rows {
        l.monitor_of.insert(w.to_string(), m.to_string());
        if *shown {
            l.shown.insert(m.to_string(), w.to_string());
        }
    }
    l
}

/// The case that hurt: workspace 11 showed on the Studio Display, an
/// Agent Display took it, and the old guard moved it to the main monitor.
#[test]
fn puts_workspaces_back_where_they_were() {
    let before = layout(
        &[
            ("1", "Built-in", true),
            ("10", "Studio", false),
            ("11", "Studio", true),
        ],
        "1",
    );
    let remembered = merged(None, before.clone());
    assert_eq!(remembered, before);

    // AeroSpace shows 11 on the new display, and 10 on the Studio.
    let taken = layout(
        &[
            ("1", "Built-in", true),
            ("10", "Studio", true),
            ("11", "Agent Screen 1", true),
        ],
        "1",
    );
    let kept = merged(Some(remembered), taken);
    assert_eq!(kept.monitor_of["11"], "Studio");
    assert_eq!(
        kept.shown["Studio"], "10",
        "what the user's monitor shows now"
    );
    assert!(!kept.shown.contains_key("Agent Screen 1"));

    // Moved back, 11 is on the Studio again but hidden behind 10.
    let back = layout(
        &[
            ("1", "Built-in", true),
            ("10", "Studio", true),
            ("11", "Studio", false),
        ],
        "1",
    );
    assert_eq!(to_show(&before, &back), vec!["11".to_string()]);
    assert!(to_show(&before, &before).is_empty());
}

#[test]
fn skips_comments_in_the_list() {
    let text = "ignored-monitors = [\n  'dummy', # don't touch\n  '^Agent Screen',\n]\n";
    assert!(ignores_agent_displays(text));
}

#[test]
fn writes_through_a_symlink() {
    let dir = tempfile::tempdir().unwrap();
    let (real, link) = (
        dir.path().join("real.toml"),
        dir.path().join("aerospace.toml"),
    );
    fs_err::write(&real, "old").unwrap();
    std::os::unix::fs::symlink(&real, &link).unwrap();
    replace(&link, "new").unwrap();
    assert!(
        fs_err::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(fs_err::read_to_string(&real).unwrap(), "new");
}

/// Reads the AeroSpace running on this Mac; changes nothing.
#[test]
#[ignore = "reads the AeroSpace running on this Mac, which CI does not have"]
#[expect(
    clippy::print_stdout,
    reason = "a manual diagnostic whose output is the point; run with --nocapture"
)]
fn reads_the_running_aerospace() {
    println!("ignoring: {:?}, config: {:?}", ignoring(), config_path());
}

#[test]
fn adds_agent_displays_to_a_config() {
    let fresh =
        with_agent_displays_ignored("start-at-login = true\n\n[gaps]\ninner.horizontal = 8\n");
    assert!(fresh.contains("ignored-monitors = ['^Agent Screen']\n\nstart-at-login"));
    assert!(ignores_agent_displays(&fresh));

    let listed = with_agent_displays_ignored("ignored-monitors = ['dummy']\n");
    assert_eq!(listed, "ignored-monitors = ['^Agent Screen', 'dummy']\n");

    let bracket = with_agent_displays_ignored("ignored-monitors = ['DELL [0-9]']\n");
    assert_eq!(
        bracket,
        "ignored-monitors = ['^Agent Screen', 'DELL [0-9]']\n"
    );
    assert!(!ignores_agent_displays(
        "ignored-monitors = ['DELL [0-9]']\n"
    ));

    let empty = with_agent_displays_ignored("ignored-monitors = []\n");
    assert_eq!(empty, "ignored-monitors = ['^Agent Screen']\n");
}

#[test]
fn the_guard_runs_without_omniwm_and_stops_only_for_protecting_aerospace() {
    assert!(needs_guard(Some(Ignoring::Available)));
    assert!(needs_guard(Some(Ignoring::Unsupported)));
    assert!(!needs_guard(Some(Ignoring::Yes)));
    assert!(!needs_guard(None));
}
