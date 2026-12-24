//! The displays through an update's restart: this run hands them to the
//! next one, by way of the Display Holder (`mac::display::holder`).

use super::{Core, DisplayHandle, Spare, label_soon};
use crate::mac::display::holder::{self, Resumed};
use crate::mac::display::{self, VirtualDisplay};
use crate::mac::{claims, colorsync, devtools};
use crate::model::{DisplayId, Displays, EndReason, Kept};
use agent_screen_mcp::process;
use gpui::{AsyncApp, Context, Entity};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::os::fd::{AsFd, OwnedFd};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// How long the holder waits for the next run. Installing takes seconds,
/// but macOS may ask the user for their password first.
const NEXT_RUN_WAIT: Duration = Duration::from_mins(3);

/// How long the restart waits for messages on their way to browsers.
const PIPES_WAIT: Duration = Duration::from_secs(1);

/// How often the app looks whether the clients of kept displays still run.
const CLIENTS_EVERY: Duration = Duration::from_secs(2);

/// What the next run needs. A field added later needs `serde(default)`: a
/// note that doesn't read ends the displays, as a restart without one does.
#[derive(Default, Serialize, Deserialize)]
pub(crate) struct Note {
    model: Kept,
    handles: Vec<Handle>,
    claims: claims::Handed,
    pipes: Vec<devtools::KeptPipe>,
    /// The MCP process of each session with a live display.
    clients: BTreeMap<String, Client>,
    /// Where the web preview listened: the links agents gave stay good.
    pub preview_port: Option<u16>,
}

#[derive(Serialize, Deserialize)]
struct Handle {
    id: DisplayId,
    name: String,
    size: (f64, f64),
    /// Its serial, and the first of its instance's range.
    serial: (u32, u32),
    role: Role,
    /// Its web preview's token.
    preview: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
enum Role {
    /// One of the model's displays.
    Used,
    Spare,
    Retiring,
    Filler,
}

/// A process that may call again.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Client {
    pid: i64,
    start_us: u64,
}

impl Client {
    pub(crate) fn of(pid: i32) -> Option<Self> {
        let pid = i64::from(pid);
        process::start_us(pid).map(|start_us| Self { pid, start_us })
    }

    fn runs(&self) -> bool {
        process::start_us(self.pid) == Some(self.start_us)
    }
}

fn path() -> PathBuf {
    let name = match agent_screen_mcp::endpoint::instance() {
        Some(instance) => format!("displays-{instance}.sock"),
        None => "displays.sock".into(),
    };
    agent_screen_mcp::endpoint::state_dir().join(name)
}

impl Core {
    /// The displays as they are, for the next run. `client` names the MCP
    /// process behind a connection.
    pub(crate) fn note(&self, client: impl Fn(u64) -> Option<Client>) -> Note {
        let handle = |h: &VirtualDisplay, name: &str, size, role| {
            Some(Handle {
                id: h.id,
                name: name.into(),
                size,
                serial: h.lease()?,
                role,
                preview: crate::web::token(h.id),
            })
        };
        let unnamed = |(id, serial), role| Handle {
            id,
            name: String::new(),
            size: (0.0, 0.0),
            serial,
            role,
            preview: None,
        };
        let used = self.displays.virtual_displays().filter_map(|d| {
            let DisplayHandle::Virtual(h) = &d.handle else {
                return None;
            };
            handle(h, &d.name, (d.width, d.height), Role::Used)
        });
        let spares = self
            .spares
            .iter()
            .filter_map(|s| handle(&s.handle, &s.name, s.size, Role::Spare));
        let retiring = self
            .retiring
            .iter()
            .filter_map(|h| Some(unnamed((h.id, h.lease()?), Role::Retiring)));
        let fillers = display::fillers()
            .into_iter()
            .map(|f| unnamed(f, Role::Filler));
        Note {
            model: self.displays.kept(),
            handles: used.chain(spares).chain(retiring).chain(fillers).collect(),
            clients: clients(&self.displays, &self.awaited, client),
            preview_port: crate::web::port(),
            ..Note::default()
        }
    }

    fn resume(&mut self, taken: &mut Resumed<Note>, cx: &mut Context<Self>) {
        let handles = std::mem::take(&mut taken.note.handles);
        let mut used = FxHashMap::default();
        let mut previews = FxHashMap::default();
        for Handle {
            id,
            name,
            size,
            serial,
            role,
            preview,
        } in handles
        {
            let Some(handle) = VirtualDisplay::resumed(taken, id, &name, serial) else {
                continue;
            };
            if let Some((serial, slot)) = handle.serial() {
                colorsync::remember(serial, slot, id);
            }
            match role {
                Role::Used => {
                    used.insert(id, handle);
                    previews.insert(id, preview);
                }
                Role::Spare => self.spares.push(Spare {
                    handle,
                    name,
                    size,
                    since: Instant::now(),
                }),
                Role::Retiring => self.retiring.push(handle),
                Role::Filler => display::add_filler(handle),
            }
        }
        let model = std::mem::take(&mut taken.note.model);
        let now = self.elapsed_ms();
        self.displays.restore(
            model,
            |id| used.remove(&id).map(DisplayHandle::Virtual),
            now,
        );
        let restored: Vec<_> = self
            .displays
            .virtual_displays()
            .map(|d| (d.id, d.is_live().then(|| d.started.clone())))
            .collect();
        for (id, started) in restored {
            // A preview the user stopped stays stopped.
            if let Some(token) = previews.remove(&id).flatten() {
                self.open_preview(id, Some(&token));
            }
            self.settled_in(id, cx);
            let running = started
                .into_iter()
                .flatten()
                .filter(|&pid| process::start_us(i64::from(pid)).is_some());
            super::hooks::catch_again(self, id, running.collect(), cx);
        }
        self.repark(cx);
        self.hold_modes(cx);
    }

    /// Share a display's preview, at the link of `token` from the last run
    /// or at a new one.
    pub(super) fn open_preview(&self, id: DisplayId, token: Option<&str>) {
        if let Some(display) = self.displays.get(id) {
            let size = (display.width, display.height);
            let _ = crate::web::register_display(id, display.label(), size, token);
        }
    }

    /// What follows a display's place in the model, new or kept: its label
    /// and the place it is parked at.
    pub(super) fn settled_in(&mut self, id: DisplayId, cx: &mut Context<Self>) {
        label_soon(id, cx);
        self.tucked.insert(id);
        self.repark_state
            .note_adopted(id, crate::mac::cg::display_bounds(id));
        cx.notify();
    }

    /// The Display Holder went, and macOS removed every display with it:
    /// their sessions hear that they ended.
    pub(crate) fn displays_lost(&mut self, cx: &mut Context<Self>) {
        self.spares.clear();
        display::drop_fillers();
        for id in self.displays.parkable_ids() {
            self.end(id, EndReason::Disconnected, cx);
            self.remove_with(id, &super::SpareSnapshot::default(), cx);
        }
        self.retiring.clear();
        holder::cleared();
    }

    /// Disconnect the kept displays whose client is gone. True while some
    /// still wait for theirs.
    fn check_clients(&mut self, cx: &mut Context<Self>) -> bool {
        let now = self.elapsed_ms();
        let awaited = &self.awaited;
        let stopped = self.displays.stop_awaiting(now, |d| {
            d.session()
                .and_then(|key| awaited.get(key))
                .is_some_and(Client::runs)
        });
        if stopped {
            self.expire_after_grace(cx);
        }
        let waits = self.displays.list.iter().any(|d| d.awaits_client);
        if !waits {
            self.awaited.clear();
        }
        waits
    }
}

/// The MCP process of each session with a live display: the one behind its
/// connection, or the one it is `awaited` from since the last restart.
fn clients<H>(
    displays: &Displays<H>,
    awaited: &BTreeMap<String, Client>,
    behind: impl Fn(u64) -> Option<Client>,
) -> BTreeMap<String, Client> {
    displays
        .virtual_displays()
        .filter(|d| d.is_live())
        .filter_map(|d| {
            let owner = d.owner.as_ref()?;
            let client = if d.awaits_client {
                awaited.get(&owner.session_key).cloned()
            } else {
                behind(owner.connection)
            };
            Some((owner.session_key.clone(), client?))
        })
        .collect()
}

async fn off<R: Send + 'static>(cx: &AsyncApp, f: impl FnOnce() -> R + Send + 'static) -> R {
    cx.background_executor().spawn(async move { f() }).await
}

/// What goes to the next run beside the `Note`.
pub(crate) struct Offer {
    claims: claims::Handed,
    pipes: Vec<devtools::KeptPipe>,
    ends: Vec<OwnedFd>,
}

/// Get ready to hand the displays over. Blocking: claims may wait on a
/// window manager. None without a holder.
pub(crate) fn offer() -> Option<Offer> {
    let holder = holder::pid()?;
    let (pipes, ends): (Vec<_>, Vec<_>) = devtools::hand_over(PIPES_WAIT).into_iter().unzip();
    Some(Offer {
        claims: claims::hand_over(holder),
        pipes,
        ends: ends.into_iter().flatten().collect(),
    })
}

/// Hand the displays to the holder for the next run. For the main thread's
/// last turn, so nothing changes them after `note`. False when the holder
/// can't keep them: they are then this run's to dismiss.
pub(crate) fn hand_over(offer: Offer, mut note: Note) -> bool {
    note.pipes = offer.pipes;
    note.claims = offer.claims;
    let ends: Vec<_> = offer.ends.iter().map(AsFd::as_fd).collect();
    let kept = serde_json::to_string(&note)
        .is_ok_and(|text| holder::keep(&path(), NEXT_RUN_WAIT, text, &ends));
    if kept {
        for handle in &note.handles {
            crate::lifecycle::critical_note("kept", handle.id, "for the next run");
        }
    } else {
        claims::drop_handed(&note.claims);
    }
    kept
}

/// At launch: what the last run left for this one, if it did.
pub(crate) async fn take(cx: &AsyncApp) -> Option<Resumed<Note>> {
    off(cx, || {
        holder::resume(&path(), |note| serde_json::from_str::<Note>(note).ok())
    })
    .await
}

/// Resume its displays, before any agent can call.
pub(crate) async fn restore(core: &Entity<Core>, mut taken: Resumed<Note>, cx: &mut AsyncApp) {
    let ids = core.update(cx, |core, cx| {
        core.awaited = std::mem::take(&mut taken.note.clients);
        core.resume(&mut taken, cx);
        core.virtual_ids()
    });
    off(cx, move || {
        claims::take_back(&taken.note.claims, &ids);
        devtools::resume(
            std::mem::take(&mut taken.note.pipes),
            std::mem::take(&mut taken.fds),
        );
        // Any display the note didn't name goes here, off the main thread.
        drop(taken);
    })
    .await;
    let core = core.downgrade();
    cx.spawn(async move |cx| {
        while core.update(cx, Core::check_clients).unwrap_or(false) {
            cx.background_executor().timer(CLIENTS_EVERY).await;
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{DEFAULT_SIZE, Owner};

    #[test]
    fn a_client_whose_executable_an_update_replaced_still_runs() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("AgentScreen");
        fs_err::copy("/bin/sleep", &app).unwrap();
        let mut child = std::process::Command::new(&app).arg("60").spawn().unwrap();
        let client = Client::of(child.id().cast_signed()).unwrap();
        fs_err::remove_file(&app).unwrap();
        assert!(client.runs());
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(!client.runs());
    }

    #[test]
    fn a_session_silent_since_the_last_update_keeps_its_client_through_the_next() {
        let me = Client::of(std::process::id().cast_signed()).unwrap();
        let mut first = Displays::<()>::default();
        let owner = Owner {
            session_key: "s".into(),
            client: "Claude Code".into(),
            title: "Update".into(),
            connection: 3,
        };
        first.add(7, "Agent Screen 1".into(), DEFAULT_SIZE, Some(owner), ());
        let behind = |connection| (connection == 3).then(|| me.clone());
        let mut awaited = clients(&first, &BTreeMap::new(), behind);
        assert_eq!(awaited["s"], me);

        let mut displays = first;
        for _ in 0..2 {
            let mut next = Displays::<()>::default();
            next.restore(displays.kept(), |_| Some(()), 0);
            awaited = clients(&next, &awaited, |_| None);
            assert_eq!(awaited["s"], me);
            displays = next;
        }
    }
}
