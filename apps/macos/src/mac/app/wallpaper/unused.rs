//! Removes the pictures `own_picture` drew that no display has used for
//! weeks. Every instance draws into one folder, and versions before
//! `display_picture::label` drew one picture per display.

use super::{AskedScreen, own_pictures, pixels, screen_name, screen_number};
use crate::mac::cg;
use agent_screen_model::display_picture::Drawn;
use objc2::MainThreadMarker;
use objc2_app_kit::NSScreen;
use rustix::fs::{AtFlags, Mode, OFlags};
use std::fs::{File, FileTimes, Metadata};
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Every online screen but AeroSpace's closet, as the displays were when
/// `layout` was read.
pub(crate) struct Screens {
    screens: Vec<OnlineScreen>,
    layout: cg::DisplayChangeState,
}

struct OnlineScreen {
    asked: AskedScreen,
    name: String,
    size: (u32, u32),
}

impl Screens {
    /// None while displays change, and when `AppKit` and `CoreGraphics` don't
    /// agree on every online display: a mirrored one has no screen to ask
    /// about.
    pub(crate) fn online(mtm: MainThreadMarker) -> Option<Self> {
        let layout = cg::display_change_state();
        if layout.reconfiguring {
            return None;
        }
        let listed = NSScreen::screens(mtm);
        let screens = cg::try_online()?
            .into_iter()
            .filter(|&id| !cg::is_closet(id))
            .map(|id| {
                let screen = listed.iter().find(|s| screen_number(s) == Some(id))?;
                let (frame, bounds) = (screen.frame().size, cg::display_bounds(id));
                let settled = (frame.width - bounds.width).abs() < 1.0
                    && (frame.height - bounds.height).abs() < 1.0;
                settled.then_some(OnlineScreen {
                    name: screen_name(id, mtm)?,
                    size: pixels(&screen),
                    asked: AskedScreen(screen),
                })
            })
            .collect::<Option<Vec<_>>>()?;
        (!screens.is_empty()).then_some(Self { screens, layout })
    }

    /// Remove those of `unused` no screen needs, until a display changes. As
    /// slow as `AskedScreen::picture`: call it off the main thread.
    pub(crate) fn remove_unneeded(&self, unused: &Unused) {
        let settled = || cg::display_change_state() == self.layout;
        sweep(unused, || self.needs(), &settled, SystemTime::now());
    }

    /// None when macOS doesn't say what a screen shows.
    fn needs(&self) -> Option<Vec<Need>> {
        self.screens
            .iter()
            .map(|screen| {
                Some(Need {
                    screen: screen.name.clone(),
                    size: screen.size,
                    shown: screen.asked.picture()?.lastPathComponent()?.to_string(),
                })
            })
            .collect()
    }
}

/// What one screen keeps: the picture it shows, and those of its name and
/// size, one of which it may be getting now.
struct Need {
    screen: String,
    size: (u32, u32),
    shown: String,
}

/// Pictures old enough to go unless a screen needs them.
pub(crate) struct Unused {
    folder: Folder,
    files: Vec<String>,
}

/// None when there are none. Reads the folder: call it off the main thread.
pub(crate) fn unused_pictures() -> Option<Unused> {
    find(&own_pictures()?, SystemTime::now()).filter(|unused| !unused.files.is_empty())
}

fn find(path: &Path, now: SystemTime) -> Option<Unused> {
    let folder = Folder::open(path)?;
    let files = fs_err::read_dir(path)
        .ok()?
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| {
            Drawn::parse(name).is_some_and(|drawn| {
                folder
                    .picture(name)
                    .is_some_and(|picture| picture.expired(drawn, now))
            })
        })
        .collect();
    Some(Unused { folder, files })
}

/// Remove those of `unused` that no screen needs, and count them. `needs`
/// can take seconds, and a display that comes meanwhile may take any of
/// them, so nothing more goes once `settled` is false.
fn sweep(
    unused: &Unused,
    needs: impl FnOnce() -> Option<Vec<Need>>,
    settled: &dyn Fn() -> bool,
    now: SystemTime,
) -> usize {
    let Some(needs) = needs() else {
        tracing::info!("kept unused desktop pictures: a screen didn't say what it shows");
        return 0;
    };
    let folder = &unused.folder;
    let mut removed = 0;
    for name in &unused.files {
        if needs.iter().any(|need| need.shown == *name) {
            folder.mark_used(name, now);
            continue;
        }
        let Some(drawn) = Drawn::parse(name) else {
            continue;
        };
        if needs.iter().any(|need| drawn.fits(&need.screen, need.size)) {
            continue;
        }
        let Some(picture) = folder
            .picture(name)
            .filter(|picture| picture.expired(drawn, now) && picture.has_size(drawn))
        else {
            continue;
        };
        if !settled() || !folder.in_place() {
            tracing::info!("stopped removing desktop pictures: a display or the folder changed");
            break;
        }
        match folder.remove(name, &picture) {
            Ok(()) => removed += 1,
            Err(error) => tracing::warn!("desktop picture {name} not removed: {error}"),
        }
    }
    tracing::info!("removed {removed} unused desktop pictures");
    removed
}

/// Note that a display uses `picture`, if Agent Screen drew it.
pub(super) fn mark_used(picture: &Path, now: SystemTime) {
    let name = picture.file_name().and_then(|name| name.to_str());
    if let (Some(folder), Some(name)) = (picture.parent(), name)
        && Drawn::parse(name).is_some()
        && let Some(folder) = Folder::open(folder)
    {
        folder.mark_used(name, now);
    }
}

/// A folder by its handle: what is looked at and removed is in the folder
/// that was opened, whatever its path leads to later.
struct Folder {
    path: PathBuf,
    handle: File,
}

impl Folder {
    /// None for a link: what it leads to is the user's.
    fn open(path: &Path) -> Option<Self> {
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let handle = rustix::fs::open(path, flags, Mode::empty()).ok()?;
        Some(Self {
            path: path.to_owned(),
            handle: handle.into(),
        })
    }

    /// Whether the path still leads here: a folder the user moved away is
    /// theirs to keep.
    fn in_place(&self) -> bool {
        fs_err::symlink_metadata(&self.path)
            .is_ok_and(|now| self.handle.metadata().is_ok_and(|then| same(&now, &then)))
    }

    /// The file `name`. None for what Agent Screen never writes: a folder, a
    /// link, or a file that has another name too.
    fn picture(&self, name: &str) -> Option<Picture> {
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let file: File = rustix::fs::openat(&self.handle, name, flags, Mode::empty())
            .ok()?
            .into();
        let meta = file.metadata().ok()?;
        (meta.is_file() && meta.nlink() == 1).then_some(Picture { file, meta })
    }

    /// Remove `picture`, unless `name` is another file by now.
    fn remove(&self, name: &str, picture: &Picture) -> std::io::Result<()> {
        let now = self.picture(name);
        if !now.is_some_and(|now| same(&now.meta, &picture.meta)) {
            return Err(std::io::Error::other("the file changed"));
        }
        Ok(rustix::fs::unlinkat(&self.handle, name, AtFlags::empty())?)
    }

    /// Once a day, in the access time: macOS may keep bitmaps by the time a
    /// picture was last changed, so that stays as it is.
    fn mark_used(&self, name: &str, now: SystemTime) {
        let Some(picture) = self.picture(name) else {
            return;
        };
        if picture.unused(now).is_none_or(|unused| unused < MARK_EVERY) {
            return;
        }
        let times = FileTimes::new().set_accessed(now);
        if let Err(error) = picture.file.set_times(times) {
            tracing::warn!("desktop picture {name} not marked as used: {error}");
        }
    }
}

const MARK_EVERY: Duration = Duration::from_hours(24);

struct Picture {
    file: File,
    meta: Metadata,
}

impl Picture {
    /// How long ago it was drawn or last used, None when that isn't known.
    fn unused(&self, now: SystemTime) -> Option<Duration> {
        let used = self.meta.modified().ok()?.max(self.meta.accessed().ok()?);
        now.duration_since(used).ok()
    }

    fn expired(&self, drawn: Drawn<'_>, now: SystemTime) -> bool {
        self.unused(now).is_some_and(|unused| drawn.expired(unused))
    }

    /// Whether this is a PNG of the size its name says, as a picture of the
    /// user's saved under that name is not likely to be.
    fn has_size(&self, drawn: Drawn<'_>) -> bool {
        let mut start = [0; 24];
        let read = (&self.file).read_exact(&mut start);
        let (kind, size) = start.split_at(16);
        let (width, height) = size.split_at(4);
        read.is_ok()
            && kind == b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"
            && width == drawn.width.to_be_bytes()
            && height == drawn.height.to_be_bytes()
    }
}

fn same(a: &Metadata, b: &Metadata) -> bool {
    (a.dev(), a.ino()) == (b.dev(), b.ino())
}

#[cfg(test)]
mod tests;
