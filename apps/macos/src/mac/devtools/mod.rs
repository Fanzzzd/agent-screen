//! A private DevTools pipe into the Chromium and Electron apps `launch_app`
//! starts (ADR 0010), and the drags that go through it (#37).
//!
//! Agent Screen starts such an app itself, not through `open`, with
//! `--remote-debugging-pipe`: Chromium then reads DevTools commands from fd
//! 3 and writes its answers to fd 4, which only Agent Screen holds. No port
//! opens, so no other process can connect. An app that strips the switch,
//! or Chrome on its default profile, never answers, and gets no pipe.
//!
//! Chromium and `WebKit` take a mouse event's buttons from
//! `[NSEvent pressedMouseButtons]`, WindowServer's state for the whole
//! session, which events posted to one process never set: a posted drag
//! reaches the page as moves with no button held.
//!
//! A drag in a web page goes through `Input.dispatchMouseEvent` with the
//! button held, and an HTML5 drag through `Input.dispatchDragEvent`, inside
//! the browser: nothing reaches WindowServer, so the session's button state
//! and the user's pointer stay theirs.

use crate::model::{Rect, WindowTarget};
use agent_screen_model::devtools::{self as rules, DragRoute, Engine, PageView, Viewport};
use serde_json::{Value, json};
use std::io::Read as _;
use std::os::fd::{AsRawFd as _, FromRawFd, RawFd};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

mod agents;
mod channel;
mod drag;
#[cfg(test)]
mod tests;

pub(crate) use agents::{
    any_agents, close_agents_window, end_agents, hold_agents, is_agents, mark_agents,
    on_agents_activated, quit_agents, start_users_browser,
};
pub(crate) use channel::{
    Channel, KeptPipe, channel, hand_over, has_pipe, is_piped_agents, piped_agents, resume,
};
pub(crate) use drag::Drag;

/// A launch's hold on the agents' instances: no idle quit starts until it
/// drops.
pub(crate) struct AgentsHold(());

/// The calls a drag makes to a page. `Pipe` is the real one; the tests
/// swap in a recorder to fail any step.
pub(crate) trait DragWire {
    fn hover(&self, at: (f64, f64), modifiers: i64) -> Result<(), String> {
        self.mouse("mouseMoved", at, modifiers, 0)
    }

    fn mouse(&self, kind: &str, at: (f64, f64), modifiers: i64, buttons: i64)
    -> Result<(), String>;
    fn drag_event(
        &self,
        kind: &str,
        at: (f64, f64),
        modifiers: i64,
        data: &Value,
    ) -> Result<(), String>;
    fn intercept_drags(&self, enabled: bool) -> Result<(), String>;
    /// The data of an HTML5 drag the page started, taken.
    fn take_intercepted(&self) -> Option<Value>;
    fn forget_intercepted(&self);
}

/// The app's DevTools pipe to one page.
pub(crate) struct Pipe(Page);

/// Where a page the pipe asked for went.
#[derive(Debug)]
pub(crate) enum NewPage {
    /// Into a new window, which the launch's catch takes: the window that
    /// shows `target`.
    Window { target: String },
    /// Into a window that was open already, as a tab: Dia ignores
    /// `newWindow`. Its window's frame, in global points.
    Tab { target: String, bounds: Rect },
    /// Nowhere: the browser keeps its pages in windows Chromium gives no
    /// frame for, as Dia does, and made one that never shows, now closed.
    Frameless,
    /// The browser didn't say.
    Unknown,
}

/// Whether the app at `bundle` is built on Chromium: Chrome, Edge, Brave,
/// Arc and every Electron or CEF app ship Chromium's resources in a
/// framework of their own.
pub(crate) fn is_chromium(bundle: &Path) -> bool {
    let Ok(frameworks) = fs_err::read_dir(bundle.join("Contents/Frameworks")) else {
        return false;
    };
    frameworks.flatten().any(|f| {
        let f = f.path();
        f.extension().is_some_and(|e| e == "framework")
            && (f.join("Resources/chrome_100_percent.pak").exists()
                || f.join("Versions/Current/Resources/chrome_100_percent.pak")
                    .exists())
    })
}

/// The engine of the web pages an app shows: Chromium by its framework,
/// Gecko by Firefox's, and `WebKit` for any other app with a web area.
pub(crate) fn engine(pid: i32) -> Option<Engine> {
    let bundle = super::app::bundle_of(pid)?;
    Some(if is_chromium(&bundle) {
        Engine::Chromium
    } else if bundle.join("Contents/MacOS/XUL").exists() {
        Engine::Gecko
    } else {
        Engine::WebKit
    })
}

// MARK: Starting the app

const POSIX_SPAWN_SETSID: libc::c_short = 0x0400;

unsafe extern "C" {
    /// The child is responsible for itself in TCC, as an app `open` starts
    /// is: its camera or microphone prompts name it, not Agent Screen, and
    /// it gets none of Agent Screen's grants.
    fn responsibility_spawnattrs_setdisclaim(
        attrs: *mut libc::posix_spawnattr_t,
        disclaim: libc::c_int,
    ) -> libc::c_int;
}

/// Start a process as launchd's child, not Agent Screen's: while the parent of
/// an app lives, `ScreenCaptureKit` leaves the sound of the app's helper
/// processes out of a capture of that app, and Chromium plays from a helper.
/// A fork starts it and exits at once.
///
/// # Safety
/// `actions` and `attrs` are initialised, and `argv` and `envp` are
/// NULL-terminated arrays of C strings.
unsafe fn spawn_orphan(
    executable: &std::ffi::CStr,
    actions: *const libc::posix_spawn_file_actions_t,
    attrs: *const libc::posix_spawnattr_t,
    argv: *const *mut libc::c_char,
    envp: *const *mut libc::c_char,
) -> std::io::Result<libc::pid_t> {
    let (mut reader, writer) = std::io::pipe()?;
    let report = writer.as_raw_fd();
    // SAFETY: the fork only calls `posix_spawn`, `write` and `_exit`, on memory made before it. The caller vouches for
    // the spawn's arguments, and `started` is as long as the `write` says.
    let fork = unsafe {
        let fork = libc::fork();
        if fork == 0 {
            let mut started: [libc::c_int; 2] = [0; 2];
            started[0] = libc::posix_spawn(
                &raw mut started[1],
                executable.as_ptr(),
                actions,
                attrs,
                argv,
                envp,
            );
            libc::write(report, started.as_ptr().cast(), size_of_val(&started));
            libc::_exit(0);
        }
        fork
    };
    if fork < 0 {
        return Err(std::io::Error::last_os_error());
    }
    drop(writer);
    let (mut error, mut pid) = ([0; 4], [0; 4]);
    let read = reader
        .read_exact(&mut error)
        .and_then(|()| reader.read_exact(&mut pid));
    // SAFETY: `fork` is this function's own child, reaped once here; a null status is allowed.
    while unsafe { libc::waitpid(fork, std::ptr::null_mut(), 0) } < 0
        && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
    {}
    read?;
    match i32::from_ne_bytes(error) {
        0 => Ok(i32::from_ne_bytes(pid)),
        error => Err(std::io::Error::from_raw_os_error(error)),
    }
}

fn c_string(s: &str) -> std::io::Result<std::ffi::CString> {
    std::ffi::CString::new(s).map_err(|_| std::io::Error::other("a NUL in an argument"))
}

/// Two pipes, every end close-on-exec, so no other child inherits them.
fn pipe() -> std::io::Result<(RawFd, RawFd)> {
    let mut fds = [0; 2];
    // SAFETY: `fds` is an array of the two ints `pipe` fills in.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    for fd in fds {
        // SAFETY: `fd` is a descriptor just returned by `pipe`; `F_SETFD` takes the flags by value.
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    Ok((fds[0], fds[1]))
}

/// The environment an app gets from Agent Screen: its own, without what
/// marks a process as Agent Screen, plus `extra`.
fn environment(extra: &[(String, String)]) -> Vec<String> {
    let mut vars: Vec<(String, String)> = std::env::vars()
        .filter(|(k, _)| {
            !k.starts_with("AGENTSCREEN_")
                && !matches!(k.as_str(), "__CFBundleIdentifier" | "XPC_SERVICE_NAME")
        })
        .collect();
    for (k, v) in extra {
        vars.retain(|(name, _)| name != k);
        vars.push((k.clone(), v.clone()));
    }
    vars.into_iter().map(|(k, v)| format!("{k}={v}")).collect()
}

/// Start the app at `bundle` with a DevTools pipe and `arguments` after the
/// switch, as `open -n` would start a new instance: its own session, its
/// own TCC responsibility, the working directory /, nothing on stdin and
/// stdout, and no other descriptor of Agent Screen's. The new pid; the
/// pipe registers once the app answers on it.
pub(crate) fn spawn(
    bundle: &Path,
    arguments: &[String],
    extra_environment: &[(String, String)],
) -> std::io::Result<i32> {
    let executable = super::app::main_executable(bundle)
        .ok_or_else(|| std::io::Error::other("no executable in the bundle"))?;
    let executable = c_string(&executable.to_string_lossy())?;
    let mut argv = vec![executable.clone(), c_string("--remote-debugging-pipe")?];
    for a in arguments {
        argv.push(c_string(a)?);
    }
    let envp = environment(extra_environment)
        .iter()
        .map(|e| c_string(e))
        .collect::<std::io::Result<Vec<_>>>()?;
    let mut argv_ptrs: Vec<*mut libc::c_char> =
        argv.iter().map(|a| a.as_ptr().cast_mut()).collect();
    argv_ptrs.push(std::ptr::null_mut());
    let mut envp_ptrs: Vec<*mut libc::c_char> =
        envp.iter().map(|e| e.as_ptr().cast_mut()).collect();
    envp_ptrs.push(std::ptr::null_mut());

    // Commands go from `to_app.1` to the app's fd 3; answers come from its
    // fd 4 to `from_app.0`.
    let to_app = pipe()?;
    let from_app = match pipe() {
        Ok(p) => p,
        Err(e) => {
            // SAFETY: both descriptors came from `pipe` above and are not used again.
            unsafe {
                libc::close(to_app.0);
                libc::close(to_app.1);
            }
            return Err(e);
        }
    };
    let null = c"/dev/null";
    let root = c"/";
    // SAFETY: `actions` and `attrs` are valid locals initialised before use and destroyed once after the spawn;
    // every path string is a NUL-terminated C string, and `argv_ptrs` and `envp_ptrs` are NULL-terminated arrays of
    // pointers into `argv` and `envp`, all outliving the call. The descriptors duped into the child are valid, and the
    // parent's child-side ends are closed exactly once here.
    let started = unsafe {
        let mut actions: libc::posix_spawn_file_actions_t = std::ptr::null_mut();
        let mut attrs: libc::posix_spawnattr_t = std::ptr::null_mut();
        libc::posix_spawn_file_actions_init(&raw mut actions);
        libc::posix_spawnattr_init(&raw mut attrs);
        libc::posix_spawn_file_actions_addopen(
            &raw mut actions,
            0,
            null.as_ptr(),
            libc::O_RDONLY,
            0,
        );
        libc::posix_spawn_file_actions_addopen(
            &raw mut actions,
            1,
            null.as_ptr(),
            libc::O_WRONLY,
            0,
        );
        libc::posix_spawn_file_actions_addopen(
            &raw mut actions,
            2,
            null.as_ptr(),
            libc::O_WRONLY,
            0,
        );
        libc::posix_spawn_file_actions_adddup2(&raw mut actions, to_app.0, 3);
        libc::posix_spawn_file_actions_adddup2(&raw mut actions, from_app.1, 4);
        libc::posix_spawn_file_actions_addchdir_np(&raw mut actions, root.as_ptr());
        let mut all: libc::sigset_t = 0;
        let mut none: libc::sigset_t = 0;
        libc::sigfillset(&raw mut all);
        libc::sigemptyset(&raw mut none);
        libc::posix_spawnattr_setsigdefault(&raw mut attrs, &raw const all);
        libc::posix_spawnattr_setsigmask(&raw mut attrs, &raw const none);
        libc::posix_spawnattr_setflags(
            &raw mut attrs,
            libc::c_short::try_from(
                libc::POSIX_SPAWN_CLOEXEC_DEFAULT
                    | libc::POSIX_SPAWN_SETSIGDEF
                    | libc::POSIX_SPAWN_SETSIGMASK,
            )
            .expect("the spawn flags fit posix_spawnattr_setflags' short")
                | POSIX_SPAWN_SETSID,
        );
        responsibility_spawnattrs_setdisclaim(&raw mut attrs, 1);
        let started = spawn_orphan(
            &executable,
            &raw const actions,
            &raw const attrs,
            argv_ptrs.as_ptr(),
            envp_ptrs.as_ptr(),
        );
        libc::posix_spawn_file_actions_destroy(&raw mut actions);
        libc::posix_spawnattr_destroy(&raw mut attrs);
        libc::close(to_app.0);
        libc::close(from_app.1);
        started
    };
    let pid = match started {
        Ok(pid) => pid,
        Err(error) => {
            // SAFETY: the parent's ends of both pipes are valid and not used again.
            unsafe {
                libc::close(to_app.1);
                libc::close(from_app.0);
            }
            return Err(error);
        }
    };
    // SAFETY: `to_app.1` is the parent's open write end of a pipe made here, and this `File` becomes its only owner.
    let writer = unsafe { std::fs::File::from_raw_fd(to_app.1) };
    // SAFETY: `from_app.0` is the parent's open read end of a pipe made here, and this `File` becomes its only owner.
    let reader = unsafe { std::fs::File::from_raw_fd(from_app.0) };
    channel::attach(pid, writer, reader, 1)?;
    tracing::info!("devtools: started pid {pid} with a pipe");
    Ok(pid)
}

// MARK: Pages

/// What a page says of where it is.
const VIEW: &str = "JSON.stringify([screenX, screenY, outerWidth, outerHeight, innerWidth, \
                    innerHeight, devicePixelRatio, document.visibilityState])";

fn page_view(value: &Value) -> Option<PageView> {
    let text = value["result"]["value"].as_str()?;
    let v: Vec<Value> = serde_json::from_str(text).ok()?;
    let n = |i: usize| v.get(i).and_then(Value::as_f64);
    Some(PageView {
        screen: (n(0)?, n(1)?),
        outer: (n(2)?, n(3)?),
        inner: (n(4)?, n(5)?),
        device_pixel_ratio: n(6)?,
        visible: v.get(7).and_then(Value::as_str) == Some("visible"),
    })
}

/// A page under a point, and where its viewport is.
pub(crate) struct Page {
    channel: Arc<Channel>,
    session: String,
    viewport: Viewport,
    window: WindowTarget,
}

impl Page {
    pub(crate) fn hover(self, at: (f64, f64), modifiers: i64) -> Result<(), String> {
        Pipe(self).hover(at, modifiers)
    }

    /// The window the page shows in.
    pub(crate) fn window(&self) -> WindowTarget {
        self.window
    }
}

/// The page of the app's that shows at a global point of `window`, whose
/// frame is `bounds`; `area` is the web area accessibility found there.
fn page_at(
    channel: Arc<Channel>,
    window: WindowTarget,
    bounds: Rect,
    area: Option<Rect>,
    at: (f64, f64),
) -> Result<Page, String> {
    let targets = channel.call("Target.getTargets", json!({}), None)?;
    let targets: Vec<String> = targets["targetInfos"]
        .as_array()
        .map(|t| {
            t.iter()
                .filter(|t| matches!(t["type"].as_str(), Some("page" | "webview")))
                .filter_map(|t| t["targetId"].as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    let sessions: Vec<String> = targets
        .iter()
        .filter_map(|t| channel.session(t).ok())
        .collect();
    // Ask every page at once: a busy background tab mustn't hold up the
    // one in front.
    let asked: Vec<_> = sessions
        .iter()
        .map(|s| {
            channel.send(
                "Runtime.evaluate",
                json!({ "expression": VIEW, "returnByValue": true, "silent": true }),
                Some(s),
            )
        })
        .collect();
    let deadline = Instant::now() + Duration::from_millis(1500);
    let mut views = Vec::new();
    let mut of = Vec::new();
    for (session, answer) in sessions.iter().zip(asked) {
        let left = deadline.saturating_duration_since(Instant::now());
        if let Ok(Ok(value)) = answer.recv_timeout(left)
            && let Some(view) = page_view(&value)
        {
            views.push(view);
            of.push(session.clone());
        }
    }
    let backing = super::cg::active_displays()
        .into_iter()
        .find(|&d| super::cg::display_bounds(d).contains(at))
        .and_then(|d| {
            let points = super::cg::display_bounds(d).width;
            super::cg::pixel_size(d).map(|(w, _)| f64::from(w) / points)
        })
        .unwrap_or(1.0);
    let (chosen, viewport) = rules::choose(bounds, area, backing, &views).ok_or_else(|| {
        tracing::info!("devtools: no page of {views:?} fits window {bounds:?}, area {area:?}");
        "no page of the app's shows there".to_string()
    })?;
    if !viewport.rect(&views[chosen]).contains(at) {
        return Err("the point is outside the page".into());
    }
    tracing::debug!(
        "devtools: the page at {at:?} is {:?}, viewport {viewport:?}",
        views[chosen]
    );
    Ok(Page {
        channel,
        session: of[chosen].clone(),
        viewport,
        window,
    })
}

/// How a drag that starts at a point goes out, and what it needs.
pub(crate) enum Route {
    Pipe(Page),
    Posted,
    /// A web page with no pipe: the app's name.
    Refused(String),
    /// A pipe, but no page of the app's matches the point.
    Unmapped(String),
}

/// How a drag starting at the global point `at` goes out: through the
/// window's app's pipe when it is in a web page and the app has one, or
/// nowhere when it is in a Chromium or `WebKit` page and the app has none.
/// Blocks on the app; call it off the main thread.
pub(crate) fn route(window: Option<(WindowTarget, Rect)>, at: (f64, f64)) -> Route {
    let Some((target, bounds)) = window else {
        return Route::Posted;
    };
    let area = super::ax::web_area_at(target, at);
    let piped = channel(target.pid, Duration::from_secs(3));
    let engine = area.and_then(|_| engine(target.pid));
    tracing::debug!(
        "devtools: drag at {at:?} in {target:?}: web area {area:?}, {engine:?}, pipe {}",
        piped.is_some()
    );
    // Without accessibility's page tree, a piped app's page is still where
    // the app says it is.
    if area.is_none()
        && let Some(channel) = piped.clone()
        && let Ok(page) = page_at(channel, target, bounds, None, at)
    {
        return Route::Pipe(page);
    }
    match rules::drag_route(area.is_some(), engine, piped.is_some()) {
        DragRoute::Posted => Route::Posted,
        DragRoute::Refused => {
            Route::Refused(super::app::name(target.pid).unwrap_or_else(|| "the app".into()))
        }
        DragRoute::Pipe => match piped.map(|c| page_at(c, target, bounds, area, at)) {
            Some(Ok(page)) => Route::Pipe(page),
            Some(Err(e)) => Route::Unmapped(e),
            None => Route::Posted,
        },
    }
}

// MARK: Selects

/// What became of choosing a web page's `<select>` option through the pipe.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SelectChoice {
    /// No pipe, or the point is in a frame from another site, which the
    /// page's script can't look into: choose another way.
    Unpiped,
    /// The script reached the page or frame at the point and found no
    /// select there, as for a button that opens a menu.
    NotSelect,
    /// The select at the point shows something other than accessibility
    /// said of the element: it may be another one. Nothing changed.
    Elsewhere,
    /// The option is chosen, with one input and one change event.
    Chosen,
    /// The select already shows the option: nothing was sent.
    Already,
    /// No option has the title; the select shows `shown`. `near` is an
    /// option whose title differs only in case.
    Missing { shown: String, near: Option<String> },
    /// The select, its fieldset, the option or its optgroup is disabled:
    /// nothing changed.
    Disabled,
    /// The page didn't answer, so the choice may or may not have run.
    Unknown(String),
    /// The user took over first: nothing was sent.
    Stopped,
}

/// Finds the select under the point, in the page or a frame of the same
/// site, and chooses the option titled as the agent asked, or says why
/// not. One script run: no option in between is chosen, and the page gets
/// one input event and one change event, as from the user's choice in the
/// open menu. A page script sees them as untrusted (`isTrusted` false), as
/// for any script's events.
const CHOOSE: &str = r"((x, y, title, expected) => {
  let doc = document, hit = null;
  for (let depth = 0; depth < 8; depth++) {
    hit = doc.elementFromPoint(x, y);
    if (!hit || !(hit instanceof doc.defaultView.HTMLIFrameElement)) break;
    let inner = null;
    try { inner = hit.contentDocument; } catch (e) { inner = null; }
    // A frame from another site: only accessibility can tell its select.
    if (!inner) return JSON.stringify({ kind: 'unreachable' });
    const box = hit.getBoundingClientRect();
    x -= box.left + hit.clientLeft;
    y -= box.top + hit.clientTop;
    doc = inner;
  }
  const select = hit && hit.closest ? hit.closest('select') : null;
  if (!select || select.multiple) return JSON.stringify({ kind: 'none' });
  const options = Array.from(select.options);
  const shown = () => select.selectedIndex >= 0 ? options[select.selectedIndex].text : '';
  if (shown() !== expected) return JSON.stringify({ kind: 'elsewhere' });
  const i = options.findIndex(o => o.text === title || o.label === title);
  if (i < 0) {
    const near = options.find(o => o.text.toLowerCase() === title.toLowerCase());
    return JSON.stringify({ kind: 'missing', shown: shown(), near: near ? near.text : null });
  }
  if (select.selectedIndex === i) return JSON.stringify({ kind: 'already' });
  if (select.matches(':disabled') || options[i].matches(':disabled')) {
    return JSON.stringify({ kind: 'disabled' });
  }
  select.selectedIndex = i;
  select.dispatchEvent(new Event('input', { bubbles: true }));
  select.dispatchEvent(new Event('change', { bubbles: true }));
  return JSON.stringify({ kind: 'chosen' });
})";

/// Choose the option titled `title` of the select at the global point `at`
/// of `window`, whose frame is `bounds`, through the app's pipe: nothing
/// reaches WindowServer, and no menu opens. `shown` is what accessibility
/// says the element shows: a select at the point that shows something
/// else may be another one, and is left alone. `stopped` is asked just
/// before the page's script runs. Blocks on the app; call it off the main
/// thread.
pub(crate) fn choose_option(
    window: WindowTarget,
    bounds: Rect,
    at: (f64, f64),
    title: &str,
    shown: &str,
    stopped: impl Fn() -> bool,
) -> SelectChoice {
    let Some(area) = super::ax::web_area_at(window, at) else {
        return SelectChoice::Unpiped;
    };
    let Some(channel) = channel(window.pid, Duration::from_millis(500)) else {
        return SelectChoice::Unpiped;
    };
    let Ok(page) = page_at(channel, window, bounds, Some(area), at) else {
        return SelectChoice::Unpiped;
    };
    let (x, y) = page.viewport.to_page(at);
    let expression = format!("{CHOOSE}({x}, {y}, {}, {})", json!(title), json!(shown));
    if stopped() {
        return SelectChoice::Stopped;
    }
    let answer = page.channel.call(
        "Runtime.evaluate",
        json!({ "expression": expression, "returnByValue": true, "silent": true }),
        Some(&page.session),
    );
    let value = match answer {
        Ok(value) => value,
        Err(e) => return SelectChoice::Unknown(e),
    };
    let Some(text) = value["result"]["value"].as_str() else {
        return SelectChoice::Unknown("the page's script returned nothing".into());
    };
    parse_choose_choice(text)
}

fn parse_choose_choice(text: &str) -> SelectChoice {
    let answer: Value = match serde_json::from_str(text) {
        Ok(value) => value,
        Err(error) => {
            return SelectChoice::Unknown(format!(
                "the page's script returned invalid JSON: {error}"
            ));
        }
    };
    let string = |key: &str| answer[key].as_str().map(String::from);
    match answer["kind"].as_str() {
        Some("chosen") => SelectChoice::Chosen,
        Some("already") => SelectChoice::Already,
        Some("disabled") => SelectChoice::Disabled,
        Some("elsewhere") => SelectChoice::Elsewhere,
        Some("none") => SelectChoice::NotSelect,
        Some("unreachable") => SelectChoice::Unpiped,
        Some("missing") => SelectChoice::Missing {
            shown: string("shown").unwrap_or_default(),
            near: string("near"),
        },
        other => SelectChoice::Unknown(format!(
            "the page's script returned an unexpected result ({other:?})"
        )),
    }
}

/// What an agent hears when its drag lands in a web page of an app that
/// has no pipe.
pub(crate) fn refused_message(app: &str) -> String {
    format!(
        "{app} shows a web page there, and a drag in a web page needs a DevTools pipe into the app, which {app} doesn't have: launch_app didn't start it with one. Agent Screen won't press the user's own mouse button for it, so nothing was sent. To drag here, start a new instance with launch_app (for a browser, with arguments such as --user-data-dir=/tmp/profile, as a browser's default profile takes no pipe). A fresh profile has separate sign-ins and does not keep the user's existing login session. If that session is required, keep this window and call request_help for the user to do the drag; starting another profile will not add a pipe to this window. To select text, click and then shift-click, or use the keyboard."
    )
}

#[cfg(test)]
mod choose_tests {
    use super::{SelectChoice, parse_choose_choice};

    #[test]
    fn only_unreachable_maps_to_unpiped_and_malformed_or_unknown_stop_safely() {
        assert_eq!(
            parse_choose_choice(r#"{"kind":"unreachable"}"#),
            SelectChoice::Unpiped
        );
        assert_eq!(
            parse_choose_choice(r#"{"kind":"chosen"}"#),
            SelectChoice::Chosen
        );
        assert_eq!(
            parse_choose_choice(r#"{"kind":"missing","shown":"Apple","near":"Cherry"}"#),
            SelectChoice::Missing {
                shown: "Apple".into(),
                near: Some("Cherry".into()),
            }
        );
        assert!(matches!(
            parse_choose_choice("not-json"),
            SelectChoice::Unknown(_)
        ));
        assert!(matches!(
            parse_choose_choice(r#"{"kind":"bogus"}"#),
            SelectChoice::Unknown(_)
        ));
        assert!(matches!(
            parse_choose_choice("{}"),
            SelectChoice::Unknown(_)
        ));
    }
}
