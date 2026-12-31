//! Removes the pictures `own_picture` drew that no display has used for
//! weeks. Every instance draws into one folder, and versions before
//! `display_picture::label` drew one picture per display.

use super::{AskedScreen, own_pictures, screen_name, screen_number};
use crate::mac::cg;
use agent_screen_model::display_picture::Drawn;
use objc2::MainThreadMarker;
use objc2_app_kit::NSScreen;
use std::fs::FileTimes;
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Every online screen but AeroSpace's closet, with its name.
pub(crate) struct Screens(Vec<(AskedScreen, String)>);

impl Screens {
    /// None unless macOS names every online display: a mirrored one, or one
    /// that just came, has no screen to ask about.
    pub(crate) fn online(mtm: MainThreadMarker) -> Option<Self> {
        let screens = NSScreen::screens(mtm);
        cg::try_online()?
            .into_iter()
            .filter(|&id| !cg::is_closet(id))
            .map(|id| {
                let screen = screens.iter().find(|s| screen_number(s) == Some(id))?;
                Some((AskedScreen(screen), screen_name(id, mtm)?))
            })
            .collect::<Option<Vec<_>>>()
            .filter(|screens| !screens.is_empty())
            .map(Self)
    }

    /// Remove those of `pictures` no screen needs, and count them. None,
    /// with nothing removed, when macOS doesn't say what a screen shows.
    /// As slow as `AskedScreen::picture`: call it off the main thread.
    pub(crate) fn remove_unneeded(&self, pictures: &[PathBuf]) -> Option<usize> {
        let mut needs = Vec::new();
        for (screen, name) in &self.0 {
            let shown = screen.picture()?.lastPathComponent()?.to_string();
            needs.push(Need {
                screen: name.clone(),
                shown,
            });
        }
        Some(remove(pictures, &needs, SystemTime::now()))
    }
}

/// What one screen keeps: the picture it shows, and those drawn for its name,
/// one of which it may be getting now.
struct Need {
    screen: String,
    shown: String,
}

/// The pictures old enough to go unless a screen needs them. Reads the
/// folder: call it off the main thread.
pub(crate) fn unused_pictures() -> Vec<PathBuf> {
    own_pictures().map_or_else(Vec::new, |folder| expired(&folder, SystemTime::now()))
}

fn expired(folder: &Path, now: SystemTime) -> Vec<PathBuf> {
    // A linked folder is the user's doing: what it holds may be too.
    if !fs_err::symlink_metadata(folder).is_ok_and(|meta| meta.is_dir()) {
        return Vec::new();
    }
    fs_err::read_dir(folder).map_or_else(
        |_| Vec::new(),
        |entries| {
            entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| drawn(path).is_some_and(|d| has_expired(path, d, now)))
                .collect()
        },
    )
}

/// Remove those of `pictures` that no screen needs and that are still
/// unused, and count them.
fn remove(pictures: &[PathBuf], needs: &[Need], now: SystemTime) -> usize {
    let mut removed = 0;
    for path in pictures {
        let Some(picture) = drawn(path) else { continue };
        let needed = needs
            .iter()
            .any(|n| picture.fits(&n.screen) || path.file_name().is_some_and(|f| *f == *n.shown));
        if needed {
            mark_used(path, now);
        } else if has_expired(path, picture, now) && has_size(path, picture) {
            match fs_err::remove_file(path) {
                Ok(()) => removed += 1,
                Err(error) => tracing::warn!("desktop picture not removed: {error}"),
            }
        }
    }
    removed
}

/// Note that a display uses `picture`, if Agent Screen drew it: once a day,
/// in its access time. macOS may keep bitmaps by the time a picture was
/// last changed, so that stays as it is.
pub(super) fn mark_used(picture: &Path, now: SystemTime) {
    if drawn(picture).is_none() || unused_for(picture, now).is_none_or(|unused| unused < MARK_EVERY)
    {
        return;
    }
    let marked = fs_err::File::open(picture)
        .and_then(|file| file.file().set_times(FileTimes::new().set_accessed(now)));
    if let Err(error) = marked {
        tracing::warn!("desktop picture not marked as used: {error}");
    }
}

const MARK_EVERY: Duration = Duration::from_hours(24);

fn drawn(path: &Path) -> Option<Drawn<'_>> {
    Drawn::parse(path.file_name()?.to_str()?)
}

fn has_expired(path: &Path, picture: Drawn<'_>, now: SystemTime) -> bool {
    unused_for(path, now).is_some_and(|unused| picture.expired(unused))
}

/// How long ago `path` was drawn or last used. None when that isn't known,
/// and for what Agent Screen never writes: a folder, a link, or a file that
/// has another name too.
fn unused_for(path: &Path, now: SystemTime) -> Option<Duration> {
    let meta = fs_err::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.nlink() != 1 {
        return None;
    }
    let used = meta.modified().ok()?.max(meta.accessed().ok()?);
    now.duration_since(used).ok()
}

/// Whether the file is a PNG of the size its name says, as a picture of the
/// user's saved under that name is not likely to be.
fn has_size(path: &Path, picture: Drawn<'_>) -> bool {
    let mut start = [0; 24];
    let read = fs_err::File::open(path).and_then(|mut file| file.read_exact(&mut start));
    let (kind, size) = start.split_at(16);
    let (width, height) = size.split_at(4);
    read.is_ok()
        && kind == b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"
        && width == picture.width.to_be_bytes()
        && height == picture.height.to_be_bytes()
}

#[cfg(test)]
mod tests;
