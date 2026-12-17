//! Which new process is the one `launch_app` started. Every checkout of an
//! Electron project runs the same Electron.app, so a new process of the
//! bundle may be another tool's, started from a shell while the launch
//! waits for its own (issue #35). `open` hands the launch to launchd, the
//! parent of every app `LaunchServices` starts, with exactly the arguments
//! asked for.

use crate::host::{Path, PathBuf};
#[cfg(not(test))]
use crate::prelude::*;

use crate::model::{Rect, WindowTarget};

#[derive(Clone, Copy, Debug)]
pub struct TabHost {
    pub target: WindowTarget,
    pub bounds: Rect,
    pub on_destination: bool,
}

pub fn native_tab_group<'a>(subroles: impl Iterator<Item = &'a str>) -> bool {
    subroles
        .filter(|role| *role == "AXTabButton")
        .nth(1)
        .is_some()
}

/// `AppKit` orders the inactive window out and may resize the frame for the tab bar.
pub fn tab_host(
    before: &[TabHost],
    new: WindowTarget,
    frame: Rect,
    visible: impl Fn(u32) -> bool,
    has_tabs: impl FnOnce() -> bool,
) -> Option<WindowTarget> {
    let close = |a: f64, b: f64| (a - b).abs() <= 2.0;
    if before.iter().any(|w| w.target.window_id == new.window_id) {
        return None;
    }
    let mut aligned = None;
    for w in before {
        let old = w.bounds;
        if w.on_destination
            || w.target.pid != new.pid
            || !close(frame.x, old.x)
            || !close(frame.width, old.width)
        {
            continue;
        }
        let same_top = close(frame.y, old.y);
        if same_top && close(frame.height, old.height) && !visible(w.target.window_id) {
            return Some(w.target);
        }
        if same_top || close(frame.max_y(), old.max_y()) {
            aligned.get_or_insert(w.target);
        }
    }
    aligned.filter(|_| has_tabs())
}

#[cfg(test)]
mod tab_tests {
    use super::*;

    const NEW: WindowTarget = WindowTarget {
        pid: 1,
        window_id: 2,
    };
    const OLD: TabHost = TabHost {
        target: WindowTarget {
            pid: 1,
            window_id: 1,
        },
        bounds: Rect::new(0., 30., 1297., 636.),
        on_destination: false,
    };

    #[test]
    fn a_tab_needs_another_window_of_this_app_off_the_destination() {
        for before in [
            &[][..],
            &[TabHost {
                on_destination: true,
                ..OLD
            }],
            &[TabHost { target: NEW, ..OLD }],
            &[TabHost {
                target: WindowTarget {
                    pid: 2,
                    window_id: 1,
                },
                ..OLD
            }],
        ] {
            assert_eq!(tab_host(before, NEW, OLD.bounds, |_| false, || true), None);
        }
    }

    #[test]
    fn native_buttons_allow_the_tab_bar_to_shift_the_top() {
        let frame = Rect::new(1., 2., 1296., 664.);
        assert_eq!(
            tab_host(
                &[OLD],
                NEW,
                frame,
                |_| true,
                || native_tab_group(["AXTabButton", "AXTabButton", "AXButton"].into_iter())
            ),
            Some(OLD.target)
        );
        assert_eq!(tab_host(&[OLD], NEW, frame, |_| false, || false), None);
    }

    #[test]
    fn an_ordered_out_match_is_enough_without_accessibility() {
        assert_eq!(
            tab_host(&[OLD], NEW, OLD.bounds.offset(2., -1.), |_| false, || false),
            Some(OLD.target)
        );
        assert_eq!(
            tab_host(&[OLD], NEW, OLD.bounds.offset(3., 0.), |_| false, || true),
            None
        );
    }

    #[test]
    fn stacked_windows_and_inspector_controls_do_not_count() {
        for roles in [
            vec![],
            vec!["AXRadioButton", "AXRadioButton"],
            vec!["AXTabButton", "AXButton"],
        ] {
            assert_eq!(
                tab_host(
                    &[OLD],
                    NEW,
                    OLD.bounds,
                    |_| true,
                    || native_tab_group(roles.into_iter())
                ),
                None
            );
        }
    }
}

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
pub fn url_into_held_window(app_windows: &[u32], held: &crate::host::HashSet<u32>) -> bool {
    !app_windows.is_empty() && app_windows.iter().all(|w| held.contains(w))
}

/// The reasons a running app gave no new window for which `launch_app`
/// brings back the window it has, or reopens a closed one (#413): its menus
/// have no New Window, can't be read, or the app is busy. The app may well
/// have no window open at all, as `WeChat` after its main window closed.
pub const REOPEN_REASONS: &[&str] = &["no_new_window", "menus_unreadable", "app_busy"];

/// Whether `launch_app` on a running app that made no new window should
/// ask it to reopen its main window in the background, as a click on its
/// Dock icon does, without activating it (#413).
///
/// Only when the launch asked for the app itself (no document or URL, not
/// the shared agents browser instance), the app gave one of
/// [`REOPEN_REASONS`], and [`windowless`] found nothing open or put away
/// that a reopen would show on the user's screen.
#[expect(
    clippy::fn_params_excessive_bools,
    reason = "independent facts the shell reports, each named at the call site"
)]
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
/// window rather than one of the helper windows `WeChat` keeps by the dozen.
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
    pub reshow: crate::host::HashSet<u32>,
}

/// Sort a running app's windows into what `launch_app` and `place_window`
/// do about them (#413). A window Accessibility doesn't list and that isn't
/// a document window on another Space is a helper the app keeps, as the
/// dozens of off-screen windows `WeChat` holds, and its dead login window on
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
    let mut reshow = crate::host::HashSet::new();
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
/// `WeChat` never destroys its main window, so such a record outlived the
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
/// app's own name: `WeChat` lists "Weixin", `WeCom` "`WeCom`".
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

/// `value` rounded to a whole pixel; screen coordinates sit far inside `i64`.
#[expect(
    clippy::cast_possible_truncation,
    reason = "screen coordinates are far inside i64"
)]
fn whole(value: f64) -> i64 {
    value.round() as i64
}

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
        format!("--window-position={},{}", whole(area.x), whole(area.y)),
        format!("--window-size={},{}", whole(area.width), whole(area.height)),
    ]
}

/// What `launch_app` asks macOS while it finds the app an agent named.
pub trait AppLookup {
    fn by_bundle_id(&self, id: &str) -> Option<PathBuf>;
    /// The app bundle at `path`, spelled as on disk: the file system
    /// ignores case, and "finder" should name Finder.app.
    fn bundle_at(&self, path: &Path) -> Option<PathBuf>;
    fn by_name(&self, name: &str) -> Option<PathBuf>;
}

/// The folders searched for `<name>.app` before `LaunchServices` is asked by
/// name, in order. `LaunchServices` reports some apps at a path other than the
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
/// [`app_folders`] or by `LaunchServices`. Finder lives in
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
    use core::fmt::Write as _;

    let mut url = String::from("file://");
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            url.push(byte as char);
        } else {
            write!(url, "%{byte:02X}").expect("a String takes any write");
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
/// `zh_CN` and `zh_TW` locale.pak (the string English calls New Window).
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

/// A document app's New: `TextEdit`'s Edit.loctable in macOS 26, plus the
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
mod tests;
