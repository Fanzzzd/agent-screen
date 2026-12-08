//! Which new process is the one `launch_app` started. Every checkout of an
//! Electron project runs the same Electron.app, so a new process of the
//! bundle may be another tool's, started from a shell while the launch
//! waits for its own (issue #35). `open` hands the launch to launchd, the
//! parent of every app LaunchServices starts, with exactly the arguments
//! asked for.

use std::path::{Path, PathBuf};

use crate::model::Rect;

/// launchd's pid, the parent of an app `open` started.
pub const LAUNCHD: i32 = 1;

/// Whether a new instance quit, as an app that allows one instance does.
/// A process Agent Screen started itself isn't listed among the bundle's
/// running apps until it registers, a few hundred milliseconds in, so it
/// has quit only once it no longer runs at all. Taking "not listed" for
/// "quit" left a starting browser without its catch or hide, and its
/// window came onto the user's screen (#222).
pub fn has_quit(started_here: bool, runs: bool, listed: bool) -> bool {
    if started_here { !runs } else { !listed }
}

/// Whether a new window of the launched app answers the launch. A window
/// the agents' own browser instance opened for a page asked through its
/// pipe (ADR 0022) answers only when it is that page's window: the instance
/// is shared by every session, and another session's page may open a
/// window meanwhile. A starting app's windows are all its. A running app's
/// is only the one the catch took, or the one showing the file asked for,
/// which is asked of the app only when nothing else decides.
pub fn answers_launch(
    was_running: bool,
    pipe_page: Option<bool>,
    caught: bool,
    shows_file: impl FnOnce() -> bool,
) -> bool {
    match pipe_page {
        Some(is_page_window) => is_page_window,
        None => !was_running || caught || shows_file(),
    }
}

/// Whether a running app that can't open a new window may get a URL in
/// a window it already has (#309). The system sends the URL to the app's
/// front window. The app must have at least one window, and this display
/// must hold them all, including minimized, hidden and other-Space windows.
pub fn url_into_held_window(app_windows: &[u32], held: &std::collections::HashSet<u32>) -> bool {
    !app_windows.is_empty() && app_windows.iter().all(|w| held.contains(w))
}

/// The reasons a running app gave no new window for which `launch_app`
/// brings back the window it has, or reopens a closed one (#413): its menus
/// have no New Window, can't be read, or the app is busy. The app may well
/// have no window open at all, as WeChat after its main window closed.
pub const REOPEN_REASONS: &[&str] = &["no_new_window", "menus_unreadable", "app_busy"];

/// Whether `launch_app` on a running app that made no new window should
/// ask it to reopen its main window in the background, as a click on its
/// Dock icon does, without activating it (#413).
///
/// Only when the launch asked for the app itself (no document or URL, not
/// the shared agents browser instance), the app gave one of
/// [`REOPEN_REASONS`], and [`windowless`] found nothing open or put away
/// that a reopen would show on the user's screen.
pub fn should_reopen_windowless(
    was_running: bool,
    has_target: bool,
    uses_agents_instance: bool,
    reason: &str,
    may_reopen: bool,
) -> bool {
    was_running
        && !has_target
        && !uses_agents_instance
        && REOPEN_REASONS.contains(&reason)
        && may_reopen
}

/// Smallest frame, in points, of a window on another Space that Accessibility
/// doesn't list and that is still worth moving onto the display: a document
/// window rather than one of the helper windows WeChat keeps by the dozen.
const DOCUMENT_MIN: (f64, f64) = (200.0, 150.0);

/// One window of a running app, as the windowless check reads it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AppWindow {
    pub window: u32,
    /// The window server lists it on screen, at level 0 and bigger than a
    /// helper window.
    pub on_screen: bool,
    /// Whether Accessibility lists it with the app's windows, and if so
    /// whether it is minimized.
    pub ax: Option<bool>,
    /// Why it is off screen; None when it is on screen.
    pub away: Option<crate::placement::PutAway>,
    pub width: f64,
    pub height: f64,
}

impl AppWindow {
    fn document_sized(&self) -> bool {
        self.width >= DOCUMENT_MIN.0 && self.height >= DOCUMENT_MIN.1
    }
}

/// What a running app with no window on the user's Space has, for
/// `launch_app` and `place_window` (#413).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Windowless {
    /// A window of it is on screen somewhere: nothing to bring back.
    pub open: bool,
    /// Put-away windows to bring onto the display, best first: those
    /// Accessibility lists minimized, hidden or on another Space, then
    /// document-sized windows on another Space it doesn't list.
    pub recover: Vec<u32>,
    /// A reopen may run once `recover` brought nothing: no window is on
    /// screen, and none Accessibility lists is minimized, hidden or on
    /// another Space, which a reopen would show on the user's screen.
    pub may_reopen: bool,
    /// Off-screen windows a reopen may show again, which then answer it.
    pub reshow: std::collections::HashSet<u32>,
}

/// Sort a running app's windows into what `launch_app` and `place_window`
/// do about them (#413). A window Accessibility doesn't list and that isn't
/// a document window on another Space is a helper the app keeps, as the
/// dozens of off-screen windows WeChat holds, and its dead login window on
/// Space 1: it never stops a reopen. Display records play no part here: an
/// ended display's record of a closed window says nothing about the app
/// now ([`record_vetoes_reopen`]).
pub fn windowless(windows: &[AppWindow]) -> Windowless {
    use crate::placement::PutAway;
    if windows.iter().any(|w| w.on_screen) {
        return Windowless {
            open: true,
            ..Windowless::default()
        };
    }
    let mut listed: Vec<(u8, u32)> = Vec::new();
    let mut unlisted = Vec::new();
    let mut reshow = std::collections::HashSet::new();
    for w in windows {
        let Some(why) = w.away else { continue };
        match (w.ax, why) {
            (Some(_), PutAway::Minimized | PutAway::Hidden | PutAway::OtherSpace) => {
                listed.push((why.rank(), w.window));
            }
            (Some(true), _) => listed.push((PutAway::Minimized.rank(), w.window)),
            (None, PutAway::OtherSpace) if w.document_sized() => {
                unlisted.push(w.window);
                reshow.insert(w.window);
            }
            _ => {
                reshow.insert(w.window);
            }
        }
    }
    listed.sort_by_key(|&(rank, _)| rank);
    let may_reopen = listed.is_empty();
    Windowless {
        open: false,
        recover: listed.into_iter().map(|(_, w)| w).chain(unlisted).collect(),
        may_reopen,
        reshow,
    }
}

/// Whether a display's record of an app's window stops a reopen of the app
/// (#413): only a live display's record of a window that is on screen. An
/// ended or Review Display's record of a window the app closed is stale:
/// WeChat never destroys its main window, so such a record outlived the
/// display and once stopped every later reopen.
pub fn record_vetoes_reopen(display_live: bool, window_on_screen: bool) -> bool {
    display_live && window_on_screen
}

/// The Window menu as macOS and apps title it.
const WINDOW_MENU_TITLES: &[&str] = &[
    "window",
    "窗口",
    "視窗",
    "ウインドウ",
    "윈도우",
    "fenster",
    "fenêtre",
    "ventana",
    "finestra",
    "janela",
    "venster",
    "fönster",
    "vindue",
    "vindu",
    "ikkuna",
    "okno",
    "окно",
    "вікно",
    "pencere",
];

/// Window menu items that bring back a chat app's main window, beside the
/// app's own name: WeChat lists "Weixin", WeCom "WeCom".
const MAIN_WINDOW_TITLES: &[&str] = &[
    "main window",
    "主窗口",
    "主視窗",
    "weixin",
    "wechat",
    "微信",
    "wecom",
    "企业微信",
    "企業微信",
];

/// A menu bar item, with the title of the menu it is in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuBarItem {
    pub menu: String,
    pub title: String,
    pub enabled: bool,
}

/// The Window menu item that shows a running app's main window again, the
/// last step of a reopen (#413): an enabled item of the Window menu titled
/// with one of the app's names, else a main window's usual title. "Bring
/// All to Front" is never one: it activates the app.
pub fn pick_reopen_item(items: &[MenuBarItem], app_names: &[&str]) -> Option<usize> {
    let names: Vec<String> = app_names
        .iter()
        .map(|n| n.trim().to_lowercase())
        .filter(|n| !n.is_empty())
        .collect();
    let rank = |item: &MenuBarItem| {
        if !item.enabled || !is_one_of(&item.menu, WINDOW_MENU_TITLES) {
            return None;
        }
        let title = item.title.trim().to_lowercase();
        if names.contains(&title) {
            Some(0)
        } else if MAIN_WINDOW_TITLES.contains(&title.as_str()) {
            Some(1)
        } else {
            None
        }
    };
    (0..items.len())
        .filter_map(|i| rank(&items[i]).map(|r| (r, i)))
        .min()
        .map(|(_, i)| i)
}

/// Whether a process with this parent and `argv` is the instance `open`
/// started with `asked` after `--args`.
pub fn is_opened(parent: i32, argv: &[String], asked: &[String]) -> bool {
    parent == LAUNCHD && argv.get(1..) == Some(asked)
}

/// How far inside the display's edges a launched window sits, as when
/// Agent Screen moves one onto it.
pub const WINDOW_MARGIN: f64 = 40.0;

/// The switches that open a Chromium browser's windows on the display,
/// for a browser Agent Screen starts. Chrome makes its first window on the
/// main screen, clear, and draws it there about 250 ms later, unless it has
/// moved by then; it is busy starting, so a move through Accessibility may
/// come too late, and the user sees the window (#123). Chrome gives every
/// window of the process this frame, and the last of a repeated switch
/// wins, so the agent's own come after these. None for a display too small
/// to hold a window, as a removed one with empty bounds.
pub fn browser_window_switches(display: Rect) -> Vec<String> {
    let area = display.inset(WINDOW_MARGIN, WINDOW_MARGIN);
    if area.width < 1.0 || area.height < 1.0 {
        return Vec::new();
    }
    vec![
        format!(
            "--window-position={},{}",
            area.x.round() as i64,
            area.y.round() as i64
        ),
        format!(
            "--window-size={},{}",
            area.width.round() as i64,
            area.height.round() as i64
        ),
    ]
}

/// What `launch_app` asks macOS while it finds the app an agent named.
pub trait AppLookup {
    /// The app LaunchServices has for a bundle id.
    fn by_bundle_id(&self, id: &str) -> Option<PathBuf>;
    /// The app bundle at `path`, spelled as on disk: the file system
    /// ignores case, and "finder" should name Finder.app.
    fn bundle_at(&self, path: &Path) -> Option<PathBuf>;
    /// The app LaunchServices finds by name, wherever it is installed.
    fn by_name(&self, name: &str) -> Option<PathBuf>;
}

/// The folders searched for `<name>.app` before LaunchServices is asked by
/// name, in order. LaunchServices reports some apps at a path other than the
/// one the user knows, as Safari in its cryptex, so the familiar folders
/// come first.
pub fn app_folders(home: &str) -> Vec<PathBuf> {
    let system = [
        "/System/Applications",
        "/System/Applications/Utilities",
        "/System/Library/CoreServices",
        "/System/Library/CoreServices/Applications",
    ];
    ["/Applications", "/Applications/Utilities"]
        .iter()
        .map(PathBuf::from)
        .chain([Path::new(home).join("Applications")])
        .chain(system.iter().map(PathBuf::from))
        .collect()
}

/// The app bundle `launch_app` opens for `app`: an .app path (absolute or
/// from `~/`), a bundle id, or a name, with or without `.app`, found in
/// [`app_folders`] or by LaunchServices. Finder lives in
/// /System/Library/CoreServices, which the folders used to leave out
/// (#168).
pub fn find_app(app: &str, home: &str, lookup: &impl AppLookup) -> Option<PathBuf> {
    let app = app.trim();
    if app.is_empty() {
        return None;
    }
    let by_path = match app.strip_prefix("~/") {
        Some(rest) => Some(Path::new(home).join(rest)),
        None => app.starts_with('/').then(|| PathBuf::from(app)),
    };
    if let Some(path) = by_path {
        return lookup.bundle_at(&path);
    }
    if let Some(path) = lookup.by_bundle_id(app) {
        return Some(path);
    }
    let name = app.strip_suffix(".app").unwrap_or(app);
    // A name with a slash isn't a name; Path::join would read it as a path.
    if name.is_empty() || name.contains('/') {
        return None;
    }
    let bundle = format!("{name}.app");
    app_folders(home)
        .into_iter()
        .find_map(|folder| lookup.bundle_at(&folder.join(&bundle)))
        .or_else(|| lookup.by_name(name))
}

/// A file URL for an absolute path, as a browser takes it in its address
/// field: everything but unreserved characters and `/` percent-encoded.
pub fn file_url(path: &str) -> String {
    let mut url = String::from("file://");
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            url.push(byte as char);
        } else {
            url.push_str(&format!("%{byte:02X}"));
        }
    }
    url
}

/// The path of a file URL, with its percent escapes decoded.
pub fn file_url_path(url: &str) -> Option<PathBuf> {
    let rest = url.strip_prefix("file://")?;
    let rest = rest.split(['?', '#']).next().unwrap_or(rest);
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(byte) = rest
                .get(i + 1..i + 3)
                .and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(byte);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    let path = String::from_utf8(out).ok()?;
    Some(PathBuf::from(path.trim_end_matches('/')))
}

/// A menu item as `pick_new_window` sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct MenuEntry {
    pub title: String,
    pub shortcut: Option<String>,
    /// The title of the submenu's item this one sits under, if any.
    pub parent: Option<String>,
    pub has_submenu: bool,
}

/// New Window as macOS titles it: Terminal's MainMenu.loctable in macOS
/// 26 for 21 languages, and Finder's New Finder Window in English and
/// Simplified Chinese. Chrome titles it its own way in Chinese, in its
/// zh_CN and zh_TW locale.pak (the string English calls New Window).
const WINDOW_TITLES: &[&str] = &[
    "new window",
    "neues fenster",
    "nouvelle fenêtre",
    "nueva ventana",
    "nuova finestra",
    "nova janela",
    "nieuw venster",
    "nytt fönster",
    "nyt vindue",
    "nytt vindu",
    "uusi ikkuna",
    "nowe okno",
    "новое окно",
    "нове вікно",
    "yeni pencere",
    "新規ウインドウ",
    "새로운 윈도우",
    "新建窗口",
    "新增視窗",
    "打开新的窗口",
    "開新視窗",
    "new finder window",
    "新建访达窗口",
];

/// A document app's New: TextEdit's Edit.loctable in macOS 26, plus the
/// English New Document.
const DOCUMENT_TITLES: &[&str] = &[
    "new",
    "new document",
    "neu",
    "nouveau",
    "nuevo",
    "nuovo",
    "novo",
    "nieuw",
    "nytt",
    "ny",
    "uusi",
    "nowy",
    "новый",
    "новий",
    "yeni",
    "新規",
    "신규",
    "新建",
    "新增",
];

fn is_one_of(title: &str, titles: &[&str]) -> bool {
    let title = title.trim().to_lowercase();
    titles.contains(&title.as_str())
}

/// Which item opens a plain new window: one titled New Window, or the
/// Command-N item of a New Window submenu, as in Terminal, or a document
/// app's Command-N New. Command-N alone isn't enough: in Notes, Music or
/// Calendar it makes a note, playlist or event in the user's data.
pub fn pick_new_window(items: &[MenuEntry]) -> Option<usize> {
    let is_cmd_n = |e: &MenuEntry| e.shortcut.as_deref() == Some("cmd+n");
    let rank = |e: &MenuEntry| {
        if e.has_submenu {
            None
        } else if e.parent.is_none() && is_one_of(&e.title, WINDOW_TITLES) {
            Some(0)
        } else if e
            .parent
            .as_deref()
            .is_some_and(|p| is_one_of(p, WINDOW_TITLES))
            && is_cmd_n(e)
        {
            Some(1)
        } else if e.parent.is_none() && is_one_of(&e.title, DOCUMENT_TITLES) && is_cmd_n(e) {
            Some(2)
        } else {
            None
        }
    };
    (0..items.len())
        .filter_map(|i| rank(&items[i]).map(|r| (r, i)))
        .min()
        .map(|(_, i)| i)
}

/// Whether a page's address `shown` is the URL `asked` for: the same
/// scheme, host and path, letter case aside for the scheme and host, a
/// trailing slash, the query and the fragment aside. A browser adds a
/// slash to a bare host and may drop or add a query, so the comparison is
/// loose; a redirect to another page isn't the same page.
pub fn same_page(asked: &str, shown: &str) -> bool {
    fn parts(url: &str) -> Option<(String, String, String)> {
        let (scheme, rest) = url.trim().split_once("://")?;
        let rest = rest.split(['?', '#']).next().unwrap_or_default();
        let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
        let path = path.trim_end_matches('/');
        Some((
            scheme.to_ascii_lowercase(),
            host.to_ascii_lowercase(),
            path.to_string(),
        ))
    }
    matches!((parts(asked), parts(shown)), (Some(a), Some(b)) if a == b)
}

/// Whether a catch keeps a window its app couldn't describe as it showed,
/// as a busy running app's (#270), for the launch to take once the app
/// describes it, and how many windows the catch may take after. Only a
/// launch's own catch on a running app keeps one: not kept past the
/// launch, not returning windows to the user, not waiting for a file, and
/// with a window still to take. A catch on an app the launch starts takes
/// any number of windows (`left` None); its launch watches the app start
/// instead. The window kept uses up the one, so the next window the app
/// makes, such as the user's Command-N, stays where it opens.
pub fn keep_undescribed(
    kept: bool,
    returning: bool,
    for_document: bool,
    left: Option<usize>,
) -> (bool, Option<usize>) {
    match left {
        Some(n) if n > 0 && !kept && !returning && !for_document => (true, Some(n - 1)),
        _ => (false, left),
    }
}

/// A window of the app, as accessibility lists it once the app answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Listed {
    pub window: u32,
    /// The app had it before the launch asked, on screen or not:
    /// minimized, hidden or on another Space.
    pub before: bool,
    /// An Agent Display holds it.
    pub claimed: bool,
    pub on_agent_display: bool,
}

/// Which listed window is the one the busy app made for the launch (#270)
/// but couldn't describe then: `known`, by the number the app gave as it
/// showed, or else the one new window. Never a window an Agent Display
/// holds or shows, and, without its number, none when several are new: one
/// may be the user's, opened from a link in another app. The caller looks
/// only while no other launch of the app runs, whose window it could be.
pub fn undescribed_window(known: Option<u32>, listed: &[Listed]) -> Option<u32> {
    let free = |l: &&Listed| !l.claimed && !l.on_agent_display;
    if let Some(known) = known {
        return listed
            .iter()
            .filter(free)
            .find(|l| l.window == known)
            .map(|l| l.window);
    }
    let mut new = listed.iter().filter(free).filter(|l| !l.before);
    match (new.next(), new.next()) {
        (Some(l), None) => Some(l.window),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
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

    /// A Mac with these app bundles, and these in LaunchServices.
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
    const CRYPTEX_SAFARI: &str =
        "/System/Volumes/Preboot/Cryptexes/App/System/Applications/Safari.app";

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
        s.iter().map(|s| s.to_string()).collect()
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
}
