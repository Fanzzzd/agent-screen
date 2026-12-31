use super::*;
use agent_screen_model::display_picture::file_name;
use std::cell::Cell;

const DAY: Duration = Duration::from_hours(24);

fn now() -> SystemTime {
    SystemTime::now()
}

/// The start of a PNG `width` × `height`: all a check of its size reads.
fn png(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    bytes.extend(width.to_be_bytes());
    bytes.extend(height.to_be_bytes());
    bytes
}

fn age(path: &Path, unused: Duration) {
    let then = now() - unused;
    let times = FileTimes::new().set_accessed(then).set_modified(then);
    let file = fs_err::OpenOptions::new().write(true).open(path).unwrap();
    file.file().set_times(times).unwrap();
}

/// A picture as `own_picture` leaves it, last used `unused` ago.
fn drawn(folder: &Path, screen: &str, unused: Duration) -> PathBuf {
    let path = folder.join(file_name(screen, 2560, 1600, "en"));
    fs_err::write(&path, png(2560, 1600)).unwrap();
    age(&path, unused);
    path
}

const SIZE: (u32, u32) = (2560, 1600);

fn need(screen: &str, size: (u32, u32), shown: &str) -> Need {
    Need {
        screen: screen.into(),
        size,
        shown: shown.into(),
    }
}

fn name(path: &Path) -> &str {
    path.file_name().unwrap().to_str().unwrap()
}

/// The names `find` gives, in order.
fn found(folder: &Path) -> Vec<String> {
    let mut files = find(folder, now()).unwrap().files;
    files.sort();
    files
}

/// A whole sweep of `folder` with a user's monitor online besides `needs`.
fn clean(folder: &Path, mut needs: Vec<Need>) -> usize {
    needs.push(need("Studio Display", (5120, 2880), "Sequoia.heic"));
    let unused = find(folder, now()).unwrap();
    sweep(&unused, || Some(needs), &|| true, now())
}

#[test]
fn a_picture_per_ended_display_does_not_pile_up() {
    let folder = tempfile::tempdir().unwrap();
    for n in 0..401 {
        drawn(
            folder.path(),
            &format!("Agent Screen e2e 1 {n:08X}"),
            8 * DAY,
        );
    }
    let shared = drawn(folder.path(), "Agent Screen e2e 1", 8 * DAY);
    let long_unused = drawn(folder.path(), "Agent Screen 9", 31 * DAY);

    assert_eq!(clean(folder.path(), Vec::new()), 402);
    assert!(shared.exists());
    assert!(!long_unused.exists());
    assert!(
        found(folder.path()).is_empty(),
        "the next look finds nothing"
    );
}

#[test]
fn a_picture_any_screen_needs_stays() {
    let folder = tempfile::tempdir().unwrap();
    // Shown by the display it names, which another version may have made.
    let own = drawn(folder.path(), "Agent Screen 1 AAAAAAAA", 90 * DAY);
    // Being set: the display is there and still shows another picture.
    let coming = drawn(folder.path(), "Agent Screen e2e 2", 90 * DAY);
    // Shown by a screen of another name, as a user's monitor.
    let elsewhere = drawn(folder.path(), "Agent Screen 3 CCCCCCCC", 90 * DAY);
    let gone = drawn(folder.path(), "Agent Screen 1 BBBBBBBB", 90 * DAY);

    let needs = vec![
        need("Agent Screen 1 AAAAAAAA", SIZE, name(&own)),
        need(
            "Agent Screen e2e 2 DDDDDDDD",
            SIZE,
            "indigo-0123456789abcdef.png",
        ),
        need("Studio Display", (5120, 2880), name(&elsewhere)),
    ];
    assert_eq!(clean(folder.path(), needs), 1);
    assert!(own.exists() && coming.exists() && elsewhere.exists());
    assert!(!gone.exists());
    // Being shown is a use and starts the wait again; a name alone is not.
    assert_eq!(found(folder.path()), [name(&coming)]);
}

#[test]
fn a_display_that_stays_keeps_no_picture_of_another_size() {
    let folder = tempfile::tempdir().unwrap();
    let current = drawn(folder.path(), "Agent Screen 1", 90 * DAY);
    let old_size = folder
        .path()
        .join(file_name("Agent Screen 1", 2560, 1880, "en"));
    fs_err::write(&old_size, png(2560, 1880)).unwrap();
    age(&old_size, 90 * DAY);

    let needs = vec![need("Agent Screen 1 AAAAAAAA", SIZE, name(&current))];
    assert_eq!(clean(folder.path(), needs), 1);
    assert!(current.exists() && !old_size.exists());
}

#[test]
fn a_display_change_ends_the_sweep() {
    let folder = tempfile::tempdir().unwrap();
    for n in 0..5 {
        drawn(folder.path(), &format!("Agent Screen 1 {n:08X}"), 90 * DAY);
    }
    let left = || found(folder.path()).len();
    let unused = find(folder.path(), now()).unwrap();

    // While the screens are asked.
    let changed = Cell::new(false);
    let ask = || {
        changed.set(true);
        Some(Vec::new())
    };
    assert_eq!(sweep(&unused, ask, &|| !changed.get(), now()), 0);
    assert_eq!(left(), 5);

    // Between two removals.
    let looks = Cell::new(0);
    let settled = || {
        looks.set(looks.get() + 1);
        looks.get() <= 2
    };
    assert_eq!(sweep(&unused, || Some(Vec::new()), &settled, now()), 2);
    assert_eq!(left(), 3);
}

#[test]
fn nothing_goes_when_a_screen_does_not_say_what_it_shows() {
    let folder = tempfile::tempdir().unwrap();
    let picture = drawn(folder.path(), "Agent Screen 1", 90 * DAY);
    let unused = find(folder.path(), now()).unwrap();
    assert_eq!(sweep(&unused, || None, &|| true, now()), 0);
    assert!(picture.exists());
}

#[test]
fn what_agent_screen_did_not_draw_stays() {
    let folder = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let old = |path: PathBuf, bytes: &[u8]| {
        fs_err::write(&path, bytes).unwrap();
        age(&path, 90 * DAY);
        path
    };
    let numbered = |n: u32| file_name(&format!("Agent Screen {n}"), 2560, 1600, "en");
    let folder = folder.path();

    let users = old(folder.join("holiday.png"), &png(2560, 1600));
    let other_size = old(folder.join(numbered(1)), &png(800, 600));
    let not_png = old(folder.join(numbered(2)), b"notes");
    let directory = folder.join(numbered(3));
    fs_err::create_dir(&directory).unwrap();
    let target = old(outside.path().join(numbered(4)), &png(2560, 1600));
    let symlink = folder.join(numbered(4));
    fs_err::os::unix::fs::symlink(&target, &symlink).unwrap();
    let linked = old(outside.path().join(numbered(5)), &png(2560, 1600));
    let hard_link = folder.join(numbered(5));
    fs_err::hard_link(&linked, &hard_link).unwrap();

    // A link's own times can't be set back, so the look comes later.
    let later = now() + 90 * DAY;
    let unused = find(folder, later).unwrap();
    assert_eq!(sweep(&unused, || Some(Vec::new()), &|| true, later), 0);
    for path in [
        users, other_size, not_png, directory, target, linked, hard_link,
    ] {
        assert!(path.exists(), "{}", path.display());
    }
    assert!(symlink.is_symlink());
}

#[test]
fn a_linked_folder_is_left_alone() {
    let real = tempfile::tempdir().unwrap();
    let picture = drawn(real.path(), "Agent Screen 1 AAAAAAAA", 90 * DAY);
    let parent = tempfile::tempdir().unwrap();
    let link = parent.path().join("Display Pictures");
    fs_err::os::unix::fs::symlink(real.path(), &link).unwrap();
    assert!(find(&link, now()).is_none());
    let before = fs_err::metadata(&picture).unwrap().accessed().unwrap();
    mark_used(&link.join(name(&picture)), now());
    assert_eq!(
        fs_err::metadata(&picture).unwrap().accessed().unwrap(),
        before
    );
}

/// The folder is swapped once it was read, for a link or another folder that
/// holds pictures of the same names.
#[test]
fn a_folder_swapped_meanwhile_loses_nothing() {
    for linked in [true, false] {
        let parent = tempfile::tempdir().unwrap();
        let folder = parent.path().join("Display Pictures");
        let moved = parent.path().join("moved");
        let other = parent.path().join("other");
        fs_err::create_dir(&folder).unwrap();
        fs_err::create_dir(&other).unwrap();
        drawn(&folder, "Agent Screen 1", 90 * DAY);
        drawn(&other, "Agent Screen 1", 90 * DAY);

        let unused = find(&folder, now()).unwrap();
        assert_eq!(unused.files.len(), 1);
        fs_err::rename(&folder, &moved).unwrap();
        let other = if linked {
            fs_err::os::unix::fs::symlink(&other, &folder).unwrap();
            other
        } else {
            fs_err::rename(&other, &folder).unwrap();
            folder
        };
        assert_eq!(sweep(&unused, || Some(Vec::new()), &|| true, now()), 0);
        assert_eq!(found(&moved).len(), 1);
        assert_eq!(found(&other).len(), 1);
    }
}

#[test]
fn a_file_swapped_meanwhile_stays() {
    let folder = tempfile::tempdir().unwrap();
    let path = drawn(folder.path(), "Agent Screen 1", 90 * DAY);
    let opened = Folder::open(folder.path()).unwrap();
    let picture = opened.picture(name(&path)).unwrap();
    let new = folder.path().join("new");
    fs_err::write(&new, b"mine").unwrap();
    fs_err::rename(&new, &path).unwrap();
    assert!(opened.remove(name(&path), &picture).is_err());
    assert_eq!(fs_err::read(&path).unwrap(), b"mine");
}

#[test]
fn a_picture_used_since_the_look_stays() {
    let folder = tempfile::tempdir().unwrap();
    let picture = drawn(folder.path(), "Agent Screen 1", 90 * DAY);
    let unused = find(folder.path(), now()).unwrap();
    assert_eq!(unused.files, [name(&picture)]);
    mark_used(&picture, now());
    assert_eq!(sweep(&unused, || Some(Vec::new()), &|| true, now()), 0);
    assert!(picture.exists());
}

#[test]
fn a_use_leaves_the_picture_as_it_was_drawn() {
    let folder = tempfile::tempdir().unwrap();
    let picture = drawn(folder.path(), "Agent Screen 1", 29 * DAY);
    let before = fs_err::metadata(&picture).unwrap();
    mark_used(&picture, now());
    let after = fs_err::metadata(&picture).unwrap();
    assert_eq!(after.modified().unwrap(), before.modified().unwrap());
    assert!(after.accessed().unwrap() > before.accessed().unwrap());

    // The user's own picture is not touched, nor one marked today.
    let users = folder.path().join("wallpaper-1.png");
    fs_err::write(&users, b"mine").unwrap();
    age(&users, 29 * DAY);
    for path in [&users, &picture] {
        let before = fs_err::metadata(path).unwrap().accessed().unwrap();
        mark_used(path, now() + Duration::from_secs(60));
        assert_eq!(fs_err::metadata(path).unwrap().accessed().unwrap(), before);
    }
}

/// The size check must pass on what `draw_picture` writes.
#[test]
fn a_picture_the_app_draws_is_recognized() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder
        .path()
        .join(file_name("Agent Screen 1 AAAAAAAA", 640, 480, "en"));
    assert!(super::super::draw_picture(
        "Agent Screen 1",
        640,
        480,
        &path
    ));
    age(&path, 8 * DAY);
    assert_eq!(clean(folder.path(), Vec::new()), 1);
    assert!(!path.exists());
}
