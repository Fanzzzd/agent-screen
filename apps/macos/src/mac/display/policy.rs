use super::{Extending, NotMade, landing_refused};
use crate::mac::cg;
use agent_screen_model::connect_policy::{
    self, EXTEND, Extend, Holder, PolicyHold, PolicySystem, Release,
};
use agent_screen_model::landing::{self, BadUnits, CreationGuard, Now, Outcome, RecentMirrors};
use std::ffi::c_void;

/// SkyLight's calls for WindowServer's default with a new set of displays
/// (`connect_policy`), looked up once. SkyLight has no public header:
/// `SLSSetTVConnectDefaultPolicy` writes the `TVConnectPolicy` preference
/// and sends it to WindowServer, which reads it in
/// `apply_default_configuration` when a set of displays has no stored
/// arrangement.
struct PolicyCalls {
    main_connection: unsafe extern "C" fn() -> i32,
    get: unsafe extern "C" fn(i32, *mut i32) -> i32,
    set: unsafe extern "C" fn(i32, i32) -> i32,
}

fn policy_calls() -> Option<&'static PolicyCalls> {
    static CALLS: std::sync::OnceLock<Option<PolicyCalls>> = std::sync::OnceLock::new();
    CALLS.get_or_init(load_policy_calls).as_ref()
}

fn load_policy_calls() -> Option<PolicyCalls> {
    let path = c"/System/Library/PrivateFrameworks/SkyLight.framework/SkyLight";
    // SAFETY: `path` is a NUL-terminated C string literal.
    let lib = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_LAZY) };
    if lib.is_null() {
        return None;
    }
    let find = |name: &std::ffi::CStr| {
        // SAFETY: `lib` is the live handle `dlopen` returned and is never closed; `name` is a NUL-terminated C string.
        let f = unsafe { libc::dlsym(lib, name.as_ptr()) };
        (!f.is_null()).then_some(f)
    };
    // SAFETY: each symbol is the SkyLight function of that name, and the function pointer types are its C signatures:
    // `SLSMainConnectionID()` returns the connection id, and `SLSGetTVConnectDefaultPolicy` and
    // `SLSSetTVConnectDefaultPolicy` take that id and the policy (by pointer for the getter) and return a status. A
    // failed lookup returns early, so no null pointer is transmuted.
    unsafe {
        Some(PolicyCalls {
            main_connection: std::mem::transmute::<*mut c_void, unsafe extern "C" fn() -> i32>(
                find(c"SLSMainConnectionID")?,
            ),
            get: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(i32, *mut i32) -> i32>(
                find(c"SLSGetTVConnectDefaultPolicy")?,
            ),
            set: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(i32, i32) -> i32>(find(
                c"SLSSetTVConnectDefaultPolicy",
            )?),
        })
    }
}

/// `connect-policy.json` and the policy itself, for `connect_policy`'s
/// `extend` and `release`.
struct MacPolicy {
    path: std::path::PathBuf,
    session: String,
}

impl PolicySystem for MacPolicy {
    fn read(&mut self) -> Option<i32> {
        let calls = policy_calls()?;
        let mut policy = -1;
        // SAFETY: the calls were looked up from SkyLight with these signatures; `policy` is a live `i32` the getter writes through.
        let error = unsafe { (calls.get)((calls.main_connection)(), &raw mut policy) };
        (error == 0 && policy >= 0).then_some(policy)
    }

    fn set(&mut self, policy: i32) -> bool {
        let Some(calls) = policy_calls() else {
            return false;
        };
        // SAFETY: the calls were looked up from SkyLight with these signatures; the setter takes the connection id and the policy value.
        unsafe { (calls.set)((calls.main_connection)(), policy) == 0 }
    }

    fn save(&mut self, hold: &PolicyHold) -> bool {
        if hold.is_empty() {
            return match fs_err::remove_file(&self.path) {
                Ok(()) => true,
                Err(e) => e.kind() == std::io::ErrorKind::NotFound,
            };
        }
        let temp = self
            .path
            .with_extension(format!("json.{}", std::process::id()));
        let written = fs_err::write(&temp, hold.to_json().to_string())
            .and_then(|()| fs_err::rename(&temp, &self.path));
        if let Err(e) = &written {
            tracing::warn!("couldn't write {}: {e}", self.path.display());
        }
        written.is_ok()
    }

    fn alive(&self, holder: &Holder) -> bool {
        holder.session == self.session
            && i32::try_from(holder.pid)
                .ok()
                .and_then(started_us)
                .is_some_and(|started| started == holder.started_us)
    }
}

/// When process `pid` started, in microseconds since 1970. None for a
/// process that isn't running.
fn started_us(pid: i32) -> Option<u64> {
    // SAFETY: `proc_bsdinfo` is a plain C struct of integers and byte arrays, for which all-zero bytes is a valid value.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = crate::num::buffer_len_i32(size_of::<libc::proc_bsdinfo>());
    // SAFETY: `info` is writable for the `size` bytes passed, and the call fills it with a `proc_bsdinfo`, returning a different size on failure.
    let got =
        unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size) };
    (got == size).then(|| info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec)
}

/// This process as a holder of the policy.
fn this_holder() -> Option<Holder> {
    let pid = std::process::id();
    Some(Holder {
        pid,
        started_us: started_us(i32::try_from(pid).ok()?)?,
        session: session().to_owned(),
        instance: agent_screen_mcp::endpoint::instance().unwrap_or_default(),
    })
}

/// `~/Library/Application Support/Agent Screen/connect-policy.json`, one
/// for every instance: they share WindowServer's policy.
fn connect_policy_path() -> std::path::PathBuf {
    agent_screen_mcp::endpoint::state_dir().join("connect-policy.json")
}

/// Run `job` on the record, holding an exclusive lock on its `.lock`
/// sibling; nothing without the lock, and with `wait` false nothing while
/// another holds it.
fn with_policy<T>(wait: bool, job: impl FnOnce(&mut PolicyHold, &mut MacPolicy) -> T) -> Option<T> {
    let path = connect_policy_path();
    if let Some(dir) = path.parent()
        && let Err(error) = fs_err::create_dir_all(dir)
    {
        tracing::warn!("connect policy: creating {}: {error}", dir.display());
    }
    let lock = fs_err::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path.with_extension("lock"))
        .ok()?
        .into_file();
    let locked = if wait {
        lock.lock().is_ok()
    } else {
        lock.try_lock().is_ok()
    };
    if !locked {
        tracing::warn!("couldn't lock {}", path.with_extension("lock").display());
        return None;
    }
    let mut hold = fs_err::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .and_then(|v| PolicyHold::from_json(&v))
        .unwrap_or_default();
    let mut system = MacPolicy {
        path,
        session: session().to_owned(),
    };
    let out = job(&mut hold, &mut system);
    // Dropping the file releases the lock.
    drop(lock);
    Some(out)
}

/// How many `Extending` of this process are live. The record holds the
/// process once, from the first to the last: a display released while
/// another is made holds it too.
static HOLDS: parking_lot::Mutex<usize> = parking_lot::Mutex::new(0);

/// Have WindowServer extend the desktop onto a new set of displays, not
/// mirror the user's displays onto it, until the returned value drops
/// (#220). The user's policy comes back then, unless they changed it
/// meanwhile. `AGENTSCREEN_KEEP_CONNECT_POLICY` leaves it, for a test of
/// the unmirror.
pub(crate) fn extend_new_displays() -> Extending {
    if std::env::var_os("AGENTSCREEN_KEEP_CONNECT_POLICY").is_some() {
        return Extending(false);
    }
    let mut holds = HOLDS.lock();
    if *holds > 0 {
        *holds += 1;
        return Extending(true);
    }
    let held = hold_extend();
    if held {
        *holds = 1;
    }
    Extending(held)
}

/// Set the extend policy and record this process as its holder.
fn hold_extend() -> bool {
    let Some(me) = this_holder() else {
        return false;
    };
    let extended = with_policy(true, |hold, system| {
        connect_policy::extend(hold, &me, system)
    });
    match extended {
        Some(Extend::Set { was }) => crate::lifecycle::line(&format!(
            "new displays extend: TV connect policy {EXTEND}, was {was}"
        )),
        Some(Extend::Unconfirmed { was }) => {
            tracing::warn!("TV connect policy {EXTEND} not confirmed, was {was}; held anyway");
        }
        Some(Extend::Unsaved) => {
            tracing::warn!("couldn't record the TV connect policy; left as it is");
        }
        _ => {}
    }
    extended.is_some_and(Extend::held)
}

/// After a panic the app lived through: the hook set the policy back while
/// another thread's `Extending` still holds it, and later displays would
/// only count on it (#288). Hold it again while any does.
pub(crate) fn hold_again_after_panic() {
    let holds = HOLDS.lock();
    if *holds > 0 && !hold_extend() {
        tracing::warn!("couldn't hold the extend policy again after a panic");
    }
}

impl Drop for Extending {
    fn drop(&mut self) {
        if !self.0 {
            return;
        }
        let mut holds = HOLDS.lock();
        *holds = holds.saturating_sub(1);
        if *holds == 0
            && let Some(me) = this_holder()
        {
            end_policy_hold(Some(&me), true);
        }
    }
}

/// Set back the policy a process that died while holding it left
/// (`connect_policy`). At start-up.
pub(crate) fn restore_connect_policy() {
    if connect_policy_path().exists() {
        end_policy_hold(None, true);
    }
}

/// From the panic hook: a panic that aborts drops no `Extending`. Never
/// waits for the lock, since the panic may have come while this process
/// held it. What this misses, and an abort or kill, the next start or the
/// next display restores.
pub(crate) fn restore_connect_policy_after_panic() {
    let holding = HOLDS.try_lock().is_some_and(|holds| *holds > 0);
    if holding && let Some(me) = this_holder() {
        end_policy_hold(Some(&me), false);
    }
}

fn end_policy_hold(me: Option<&Holder>, wait: bool) {
    match with_policy(wait, |hold, system| {
        connect_policy::release(hold, me, system)
    }) {
        Some(Release::Restored(policy)) => {
            crate::lifecycle::line(&format!("TV connect policy back to {policy}"));
        }
        Some(Release::RestoreFailed(policy)) => {
            tracing::warn!(
                "couldn't set the TV connect policy back to {policy}; next start retries"
            );
        }
        Some(Release::Unread | Release::Unsaved) | None => {
            tracing::warn!("couldn't release the TV connect policy; next start retries");
        }
        Some(Release::StillHeld | Release::Nothing) => {}
    }
}

/// How this process's last new displays ended. Mirrors this instance
/// recorded before a restart come from its file at each decision.
static GUARD: parking_lot::Mutex<CreationGuard> = parking_lot::Mutex::new(CreationGuard::new());

/// The login session's unique id, which a logout or restart changes along
/// with WindowServer. Empty when CoreGraphics doesn't say: then no record
/// matches, and the next call asks again.
fn session() -> &'static str {
    static SESSION: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    known_session(&SESSION, cg::session_uuid)
}

fn known_session(known: &std::sync::OnceLock<String>, read: impl FnOnce() -> String) -> &str {
    if let Some(session) = known.get() {
        return session;
    }
    let session = read();
    if session.is_empty() {
        return "";
    }
    known.get_or_init(|| session)
}

/// Seconds since this process first asked.
pub(super) fn secs() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_secs()
}

/// The Mac as a decision to make a display reads it now.
fn now() -> Now<'static> {
    let units: Vec<u32> = cg::online().into_iter().map(cg::unit_number).collect();
    Now {
        next_unit: landing::next_unit(&units),
        online: units.len(),
        session: session(),
        secs: secs(),
        wall: wall(),
    }
}

/// Seconds since 1970.
pub(super) fn wall() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Whether new displays are paused because one landed on the user's
/// screen, for the menu and the "+" button to say so.
pub(crate) fn paused_by_mirror() -> bool {
    let now = now();
    crate::state::store()
        .update(|file: BadUnits| (GUARD.lock().paused_by_mirror(&file, &now), None))
        .unwrap_or_else(|_| GUARD.lock().paused_by_mirror(&BadUnits::new(), &now))
}

/// The user's Allow New Displays: forget where displays landed on their
/// screen, in this instance.
pub(crate) fn allow_new_displays() {
    GUARD.lock().clear_bad_units();
    let store = crate::state::store();
    let units = store.update(|_: BadUnits| ((), Some(BadUnits::new())));
    let mirrors = store.update(|_: RecentMirrors| ((), Some(RecentMirrors::new())));
    if let Err(error) = units.and(mirrors) {
        tracing::warn!("could not save Allow New Displays: {error}");
        return;
    }
    crate::lifecycle::line("new displays allowed again by the user");
}

/// A record that a display landed on the user's screen now, as a test
/// would see one, in this instance only (`debugShow displays-paused`).
#[cfg(debug_assertions)]
pub(crate) fn debug_pause_new_displays() {
    let now = now();
    GUARD.lock().record(
        Outcome::Mirrored {
            unit: now.next_unit,
            online: now.online,
            at: now.wall,
        },
        session(),
    );
}

/// Why Agent Screen makes no new display now, for the agent: the last new
/// display of this instance landed on the user's screen with these
/// displays online or this unit next, or parking failed twice. None while
/// it may.
pub(crate) fn creation_refusal() -> Option<String> {
    let now = now();
    crate::state::store()
        .update(|file: BadUnits| (GUARD.lock().refusal(&file, &now), None))
        .unwrap_or_else(|_| GUARD.lock().refusal(&BadUnits::new(), &now))
}

pub(super) fn record(outcome: Outcome) {
    GUARD.lock().record(outcome, session());
    if let Outcome::Mirrored { unit, online, at } = outcome {
        crate::lifecycle::line(&format!(
            "landed on the user's screen: unit {unit} with {online} displays online; no display is made while either repeats, for 30 min"
        ));
        // A test's injected landing stays in this instance.
        if !landing_refused()
            && let Err(error) = crate::state::store().update(|mut file: BadUnits| {
                file.add(session(), unit, online, at);
                ((), Some(file))
            })
        {
            tracing::warn!("could not save display landing: {error}");
        }
    }
}

/// What to tell the agent about a creation that made no display; None for
/// the plain failure message.
pub(super) fn refusal_after(not_made: &NotMade) -> Option<String> {
    match not_made {
        NotMade::Refused(why) => Some(why.clone()),
        NotMade::OnUser { .. } | NotMade::Unparked | NotMade::MacRefused => creation_refusal(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_session_is_read_once_known_and_an_empty_answer_is_asked_again() {
        let known = std::sync::OnceLock::new();
        assert_eq!(known_session(&known, String::new), "");
        assert_eq!(known_session(&known, || "A1".into()), "A1");
        assert_eq!(known_session(&known, || unreachable!()), "A1");
    }
}
