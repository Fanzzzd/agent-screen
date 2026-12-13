#[test]
fn url_into_held_window_needs_every_window_held() {
    use super::url_into_held_window;
    use std::collections::HashSet;

    let held = HashSet::from([5]);
    assert!(url_into_held_window(&[5], &held));
    assert!(!url_into_held_window(&[5, 6], &held));
    assert!(!url_into_held_window(&[], &held));
    assert!(!url_into_held_window(&[5], &HashSet::new()));
}

#[test]
fn only_the_pages_window_answers_a_launch_through_the_pipe() {
    use super::answers_launch;
    let asked = || panic!("the file is asked of the app only when nothing else decides");
    // The user's running app: only the window the launch caught.
    assert!(!answers_launch(true, None, false, || false));
    assert!(answers_launch(true, None, true, asked));
    assert!(answers_launch(true, None, false, || true));
    // The agents' instance, asked through its pipe: the page's window
    // only, even one the catch took.
    assert!(answers_launch(true, Some(true), false, asked));
    assert!(!answers_launch(true, Some(false), true, asked));
    // A starting app: any new window.
    assert!(answers_launch(false, None, false, asked));
}

#[test]
fn a_process_started_here_has_quit_only_once_it_ends() {
    use super::has_quit;
    // Started here, running, not registered yet: still starting.
    assert!(!has_quit(true, true, false));
    assert!(has_quit(true, false, false));
    // Started by `open`: its listing decides.
    assert!(has_quit(false, true, false));
    assert!(!has_quit(false, true, true));
}

use super::*;

/// A Mac with these app bundles, and these in `LaunchServices`.
struct Mac {
    bundles: Vec<&'static str>,
    ids: Vec<(&'static str, &'static str)>,
    names: Vec<(&'static str, &'static str)>,
}

impl AppLookup for Mac {
    fn by_bundle_id(&self, id: &str) -> Option<PathBuf> {
        self.ids
            .iter()
            .find(|(i, _)| i.eq_ignore_ascii_case(id))
            .map(|(_, p)| PathBuf::from(p))
    }
    fn bundle_at(&self, path: &Path) -> Option<PathBuf> {
        self.bundles
            .iter()
            .find(|b| {
                Path::new(b)
                    .as_os_str()
                    .eq_ignore_ascii_case(path.as_os_str())
            })
            .map(PathBuf::from)
    }
    fn by_name(&self, name: &str) -> Option<PathBuf> {
        self.names
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, p)| PathBuf::from(p))
    }
}

const FINDER: &str = "/System/Library/CoreServices/Finder.app";
const SAFARI: &str = "/Applications/Safari.app";
const CRYPTEX_SAFARI: &str = "/System/Volumes/Preboot/Cryptexes/App/System/Applications/Safari.app";

fn mac() -> Mac {
    Mac {
        bundles: vec![
            FINDER,
            SAFARI,
            CRYPTEX_SAFARI,
            "/System/Library/CoreServices/Applications/Archive Utility.app",
            "/Users/me/Applications/Tool.app",
            "/Users/me/Applications/Dock.app",
            "/System/Library/CoreServices/Dock.app",
            "/tmp/build/MyApp.app",
            "/Volumes/Work/Odd.app",
        ],
        ids: vec![("com.apple.finder", FINDER), ("com.apple.Safari", SAFARI)],
        names: vec![
            ("Finder", FINDER),
            ("Safari", CRYPTEX_SAFARI),
            ("Odd", "/Volumes/Work/Odd.app"),
        ],
    }
}

fn find(app: &str) -> Option<PathBuf> {
    find_app(app, "/Users/me", &mac())
}

#[test]
fn finder_is_found_by_its_name() {
    for name in ["Finder", "finder", "Finder.app", " Finder "] {
        assert_eq!(find(name), Some(PathBuf::from(FINDER)), "{name}");
    }
    assert_eq!(find("com.apple.finder"), Some(PathBuf::from(FINDER)));
}

#[test]
fn core_services_apps_are_found_by_name() {
    assert_eq!(
        find("Archive Utility"),
        Some(PathBuf::from(
            "/System/Library/CoreServices/Applications/Archive Utility.app"
        ))
    );
}

#[test]
fn the_applications_folders_come_before_launch_services() {
    assert_eq!(find("Safari"), Some(PathBuf::from(SAFARI)));
    assert_eq!(
        find("Tool"),
        Some(PathBuf::from("/Users/me/Applications/Tool.app"))
    );
}

#[test]
fn the_users_apps_come_before_system_agents() {
    assert_eq!(
        find("Dock"),
        Some(PathBuf::from("/Users/me/Applications/Dock.app"))
    );
}

#[test]
fn launch_services_finds_an_app_outside_the_folders() {
    assert_eq!(find("Odd"), Some(PathBuf::from("/Volumes/Work/Odd.app")));
}

#[test]
fn a_path_is_only_that_path() {
    assert_eq!(
        find("/tmp/build/MyApp.app"),
        Some(PathBuf::from("/tmp/build/MyApp.app"))
    );
    assert_eq!(
        find("~/Applications/Tool.app"),
        Some(PathBuf::from("/Users/me/Applications/Tool.app"))
    );
    assert_eq!(find("/tmp/build/Finder.app"), None);
}

#[test]
fn nothing_else_matches() {
    for app in ["", "  ", ".app", "NoSuchApp", "Work/Odd", "../Finder"] {
        assert_eq!(find(app), None, "{app:?}");
    }
}

#[test]
fn a_file_path_becomes_a_file_url() {
    assert_eq!(file_url("/tmp/page.html"), "file:///tmp/page.html");
    assert_eq!(
        file_url("/tmp/my page#1?.html"),
        "file:///tmp/my%20page%231%3F.html"
    );
    assert_eq!(file_url("/tmp/页.html"), "file:///tmp/%E9%A1%B5.html");
}

#[test]
fn a_browser_opens_inside_the_display() {
    let display = Rect::new(4288.0, -710.0, 1100.0, 700.0);
    assert_eq!(
        browser_window_switches(display),
        strings(&["--window-position=4328,-670", "--window-size=1020,620"])
    );
}

#[test]
fn a_removed_display_gives_no_switches() {
    assert!(browser_window_switches(Rect::default()).is_empty());
    assert!(browser_window_switches(Rect::new(0.0, 0.0, 80.0, 600.0)).is_empty());
}

fn strings(s: &[&str]) -> Vec<String> {
    s.iter().map(ToString::to_string).collect()
}

#[test]
fn the_opened_instance_matches() {
    let asked = strings(&["/work/app"]);
    let argv = strings(&["/E.app/Contents/MacOS/Electron", "/work/app"]);
    assert!(is_opened(LAUNCHD, &argv, &asked));
}

#[test]
fn a_shell_started_copy_does_not() {
    let asked = strings(&["/work/app"]);
    // Same arguments, but a shell's child.
    let argv = strings(&["/E.app/Contents/MacOS/Electron", "/work/app"]);
    assert!(!is_opened(4242, &argv, &asked));
}

#[test]
fn another_checkout_does_not() {
    let asked = strings(&["/work/app"]);
    let argv = strings(&["/E.app/Contents/MacOS/Electron", "/other/checkout"]);
    assert!(!is_opened(LAUNCHD, &argv, &asked));
    assert!(!is_opened(LAUNCHD, &strings(&["/E"]), &asked));
    assert!(!is_opened(LAUNCHD, &[], &asked));
}

#[test]
fn no_arguments_matches_none() {
    assert!(is_opened(LAUNCHD, &strings(&["/E"]), &[]));
    assert!(!is_opened(LAUNCHD, &strings(&["/E", "x"]), &[]));
}

#[test]
fn a_page_is_the_url_asked_for_by_scheme_host_and_path() {
    let asked = "http://127.0.0.1:5000/agent";
    assert!(same_page(asked, "http://127.0.0.1:5000/agent"));
    assert!(same_page(asked, "HTTP://127.0.0.1:5000/agent/?x=1#top"));
    assert!(same_page("https://Example.com", "https://example.com/"));
    assert!(!same_page(asked, "http://127.0.0.1:5000/next"));
    assert!(!same_page(asked, "https://127.0.0.1:5000/agent"));
    assert!(!same_page(asked, "http://127.0.0.1:5001/agent"));
    assert!(!same_page(asked, "about:blank"));
    assert!(!same_page(asked, ""));
}

#[test]
fn only_a_launchs_catch_keeps_a_window_the_app_cant_describe_yet() {
    assert_eq!(
        keep_undescribed(false, false, false, Some(1)),
        (true, Some(0))
    );
    // An app the launch starts: its launch watches it start.
    assert_eq!(keep_undescribed(false, false, false, None), (false, None));
    assert_eq!(
        keep_undescribed(false, false, false, Some(0)),
        (false, Some(0))
    );
    assert_eq!(
        keep_undescribed(true, false, false, Some(1)),
        (false, Some(1))
    );
    assert_eq!(keep_undescribed(false, true, false, None), (false, None));
    assert_eq!(
        keep_undescribed(false, false, true, Some(1)),
        (false, Some(1))
    );
}

#[test]
fn the_kept_window_uses_up_the_launchs_one_window() {
    // The busy app's window is kept; the user's Command-N after it
    // is neither kept nor taken.
    let (kept, left) = keep_undescribed(false, false, false, Some(1));
    assert!(kept);
    assert_eq!(left, Some(0));
    assert_eq!(
        keep_undescribed(false, false, false, left),
        (false, Some(0))
    );
}

#[test]
fn a_busy_apps_window_is_taken_only_when_nothing_else_could_be_it() {
    let new = |window| Listed {
        window,
        before: false,
        claimed: false,
        on_agent_display: false,
    };
    let old = Listed {
        before: true,
        ..new(1)
    };
    // Its number known: that window, unless a display has it.
    assert_eq!(undescribed_window(Some(2), &[old, new(2), new(3)]), Some(2));
    let shown = Listed {
        on_agent_display: true,
        ..new(2)
    };
    assert_eq!(undescribed_window(Some(2), &[shown]), None);
    let claimed = Listed {
        claimed: true,
        ..new(2)
    };
    assert_eq!(undescribed_window(Some(2), &[claimed]), None);
    assert_eq!(undescribed_window(Some(2), &[old]), None);
    // Without it: the one new window, none of the app's earlier ones.
    assert_eq!(undescribed_window(None, &[old, new(2)]), Some(2));
    // The user's minimized window, or one on another Space, was there
    // before the launch though off screen: never the new one.
    let minimized = Listed {
        before: true,
        ..new(4)
    };
    assert_eq!(undescribed_window(None, &[minimized]), None);
    assert_eq!(undescribed_window(None, &[minimized, new(2)]), Some(2));
    assert_eq!(undescribed_window(None, &[old]), None);
    // Another session's window on its display isn't counted.
    assert_eq!(
        undescribed_window(None, &[old, shown, claimed, new(3)]),
        Some(3)
    );
    // Two new, as the user's from a link in another app: neither.
    assert_eq!(undescribed_window(None, &[new(2), new(3)]), None);
}

fn menu_item(title: &str, shortcut: Option<&str>) -> MenuEntry {
    MenuEntry {
        title: title.into(),
        shortcut: shortcut.map(String::from),
        parent: None,
        has_submenu: false,
    }
}

#[test]
fn picks_the_item_that_opens_a_window() {
    // Safari and VS Code: New Window, whatever else Command-N does.
    let vscode = [
        menu_item("New Text File", Some("cmd+n")),
        menu_item("New Window", Some("cmd+shift+n")),
    ];
    assert_eq!(pick_new_window(&vscode), Some(1));
    // TextEdit: a document app's New.
    assert_eq!(
        pick_new_window(&[
            menu_item("New", Some("cmd+n")),
            menu_item("Open…", Some("cmd+o")),
        ]),
        Some(0)
    );
    // Terminal: New Window is a submenu; its Command-N item.
    let mut basic = menu_item("Basic", Some("cmd+n"));
    basic.parent = Some("New Window".into());
    let mut submenu = menu_item("New Window", None);
    submenu.has_submenu = true;
    assert_eq!(pick_new_window(&[submenu, basic]), Some(1));
    // Notes, Calendar, Music: Command-N makes the user's data.
    assert_eq!(
        pick_new_window(&[menu_item("New Note", Some("cmd+n"))]),
        None
    );
    assert_eq!(
        pick_new_window(&[menu_item("New Event", Some("cmd+n"))]),
        None
    );
    let mut playlist = menu_item("Playlist", Some("cmd+n"));
    playlist.parent = Some("New".into());
    assert_eq!(pick_new_window(&[playlist]), None);
    // Other languages, as macOS ships them: Terminal's New Window,
    // TextEdit's New, and Notes' New Note, which must pick nothing.
    for title in [
        "Neues Fenster",
        "Nouvelle fenêtre",
        "Nueva ventana",
        "Nova Janela",
        "Nowe okno",
        "Новое окно",
        "Yeni Pencere",
        "新規ウインドウ",
        "새로운 윈도우",
        "新增視窗",
    ] {
        assert_eq!(
            pick_new_window(&[menu_item(title, Some("cmd+n"))]),
            Some(0),
            "{title}"
        );
    }
    for title in [
        "Neu",
        "Nouveau",
        "Nuovo",
        "Nytt",
        "Новый",
        "新規",
        "신규",
        "新增",
    ] {
        assert_eq!(
            pick_new_window(&[menu_item(title, Some("cmd+n"))]),
            Some(0),
            "{title}"
        );
    }
    for title in [
        "Neue Notiz",
        "Nouvelle note",
        "Nueva nota",
        "新規メモ",
        "새로운 메모",
        "新建备忘录",
        "新增備忘錄",
        "Новая заметка",
        "Yeni Not",
        "Nowa notatka",
    ] {
        assert_eq!(
            pick_new_window(&[menu_item(title, Some("cmd+n"))]),
            None,
            "{title}"
        );
    }
    // Calculator: nothing.
    assert_eq!(pick_new_window(&[menu_item("Close", Some("cmd+w"))]), None);
}

#[test]
fn file_url_path_decodes_escapes_and_strips_query_and_fragment() {
    assert_eq!(
        file_url_path("file:///Users/me/My%20Notes/a%C3%A9.txt"),
        Some(PathBuf::from("/Users/me/My Notes/aé.txt"))
    );
    assert_eq!(
        file_url_path("file://localhost/tmp/x/"),
        Some(PathBuf::from("/tmp/x"))
    );
    assert_eq!(file_url_path("https://example.com"), None);
    assert_eq!(
        file_url_path("file:///tmp/a.html#sec"),
        Some(PathBuf::from("/tmp/a.html"))
    );
    assert_eq!(
        file_url_path("file:///tmp/a%2Fb.html?q=1"),
        Some(PathBuf::from("/tmp/a/b.html"))
    );
}

#[test]
fn should_reopen_windowless_only_for_windowless_running_app_without_target() {
    for reason in ["no_new_window", "menus_unreadable", "app_busy"] {
        assert!(
            should_reopen_windowless(true, false, false, reason, true),
            "{reason}"
        );
    }
    assert!(!should_reopen_windowless(
        false,
        false,
        false,
        "no_new_window",
        true
    ));
    assert!(!should_reopen_windowless(
        true,
        true,
        false,
        "no_new_window",
        true
    ));
    assert!(!should_reopen_windowless(
        true,
        false,
        true,
        "no_new_window",
        true
    ));
    assert!(!should_reopen_windowless(
        true,
        false,
        false,
        "just_started",
        true
    ));
    assert!(!should_reopen_windowless(
        true,
        false,
        false,
        "no_new_window",
        false
    ));
}

fn app_window(
    window: u32,
    ax: Option<bool>,
    away: Option<crate::placement::PutAway>,
    (width, height): (f64, f64),
) -> AppWindow {
    AppWindow {
        window,
        on_screen: away.is_none(),
        ax,
        away,
        width,
        height,
    }
}

#[test]
fn a_closed_main_window_is_reopened_past_helper_windows() {
    use crate::placement::PutAway::*;
    use std::collections::HashSet;
    // No windows at all.
    let none = windowless(&[]);
    assert!(!none.open && none.may_reopen && none.recover.is_empty());
    // WeChat after its main window closed (#413, measured live): the
    // closed main window 806, its dead login window 270 on Space 1,
    // which Accessibility doesn't list, and small helpers.
    let wechat = [
        app_window(806, None, Some(Closed), (960.0, 700.0)),
        app_window(270, None, Some(Unknown), (280.0, 380.0)),
        app_window(800, None, Some(Closed), (64.0, 64.0)),
        app_window(810, None, Some(OtherSpace), (100.0, 58.0)),
        app_window(811, None, Some(OtherSpace), (1280.0, 30.0)),
    ];
    let w = windowless(&wechat);
    assert!(!w.open && w.may_reopen && w.recover.is_empty(), "{w:?}");
    assert_eq!(w.reshow, HashSet::from([806, 270, 800, 810, 811]));
    // The user on another Space: the dead login window reads as on
    // another Space, and is only tried before the reopen.
    let mut on_space_2 = wechat;
    on_space_2[1] = app_window(270, None, Some(OtherSpace), (280.0, 380.0));
    let w = windowless(&on_space_2);
    assert!(
        w.may_reopen,
        "a helper on another Space never stops the reopen"
    );
    assert_eq!(w.recover, vec![270]);
    // An AX-listed closed window doesn't stop it either.
    let w = windowless(&[app_window(42, Some(false), Some(Closed), (800.0, 600.0))]);
    assert!(w.may_reopen && w.recover.is_empty() && w.reshow.contains(&42));
}

#[test]
fn a_put_away_window_comes_back_instead_of_a_reopen() {
    use crate::placement::PutAway::*;
    let size = (800.0, 600.0);
    let w = windowless(&[
        app_window(3, Some(false), Some(OtherSpace), size),
        app_window(2, Some(false), Some(Hidden), size),
        app_window(1, Some(true), Some(Minimized), size),
    ]);
    assert_eq!(
        w.recover,
        vec![1, 2, 3],
        "minimized, then hidden, then another Space"
    );
    assert!(
        !w.may_reopen,
        "a reopen would show them on the user's screen"
    );
    // Minimized, as AX says, whatever the Space count read.
    let w = windowless(&[app_window(1, Some(true), Some(Closed), size)]);
    assert_eq!(w.recover, vec![1]);
    assert!(!w.may_reopen);
    // Anything on screen: nothing to do.
    let w = windowless(&[
        app_window(1, Some(false), None, size),
        app_window(2, Some(true), Some(Minimized), size),
    ]);
    assert!(w.open && !w.may_reopen && w.recover.is_empty());
}

#[test]
fn only_a_live_display_holding_an_open_window_stops_a_reopen() {
    assert!(record_vetoes_reopen(true, true));
    // An ended or Review Display's record of the closed window (#413).
    assert!(!record_vetoes_reopen(false, false));
    assert!(!record_vetoes_reopen(false, true));
    // A live display's stale record of a window that closed since.
    assert!(!record_vetoes_reopen(true, false));
}

#[test]
fn the_window_menu_item_named_for_the_app_reopens_it() {
    let item = |menu: &str, title: &str, enabled| MenuBarItem {
        menu: menu.into(),
        title: title.into(),
        enabled,
    };
    // WeChat's Window menu, read live.
    let wechat = [
        item("Window", "Minimize", true),
        item("Window", "Chats", true),
        item("Window", "Bring All to Front", true),
        item("Window", "Weixin", true),
    ];
    assert_eq!(pick_reopen_item(&wechat, &["WeChat", "微信"]), Some(3));
    // WeCom's, by the app's own name.
    let wecom = [
        item("Window", "Close All", true),
        item("Window", "WeCom", true),
    ];
    assert_eq!(pick_reopen_item(&wecom, &["企业微信", "WeCom"]), Some(1));
    assert_eq!(pick_reopen_item(&wecom, &[]), Some(1));
    // The app's own name beats a usual title; disabled and other menus don't count.
    let mixed = [
        item("窗口", "主窗口", true),
        item("窗口", "Field", true),
        item("File", "Field", true),
    ];
    assert_eq!(pick_reopen_item(&mixed, &["Field"]), Some(1));
    assert_eq!(
        pick_reopen_item(&[item("Window", "Field", false)], &["Field"]),
        None
    );
    assert_eq!(
        pick_reopen_item(&[item("File", "Field", true)], &["Field"]),
        None
    );
    assert_eq!(
        pick_reopen_item(&[item("Window", "Bring All to Front", true)], &[" "]),
        None
    );
}
