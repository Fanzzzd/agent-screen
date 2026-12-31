use super::process::{PidPathCheck, arguments_in, classify_pid_path, whole_list};
use super::wallpaper::keep_picture;
use super::{
    BUILT_IN_PICTURES, ProcessWatch, bundle_from_executable_path, is_bundle_pid_running,
    read_handles_web, resolve, running_pids,
};
use std::path::{Path, PathBuf};

/// Settings shows `wallpaper::BUILT_IN`; each needs its picture here.
#[test]
fn every_built_in_wallpaper_has_its_picture() {
    let ids: Vec<&str> = BUILT_IN_PICTURES.iter().map(|(id, _, _)| *id).collect();
    let listed: Vec<&str> = agent_screen_model::wallpaper::BUILT_IN
        .iter()
        .map(|b| b.id)
        .collect();
    assert_eq!(ids, listed);
    for (id, picture, thumb) in BUILT_IN_PICTURES {
        assert!(picture.starts_with(b"\x89PNG"), "{id}");
        assert!(thumb.starts_with(b"\x89PNG"), "{id}");
    }
}

#[test]
fn a_wallpaper_that_cannot_be_copied_leaves_the_last_one() {
    let folder = tempfile::tempdir().unwrap();
    let kept = || -> Vec<PathBuf> {
        let mut paths: Vec<PathBuf> = fs_err::read_dir(folder.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        paths.sort();
        paths
    };
    let first = folder.path().join("wallpaper-1.png");
    fs_err::write(&first, b"first").unwrap();
    assert!(keep_picture(folder.path(), Path::new("/no/such/picture.png")).is_err());
    assert_eq!(kept(), std::slice::from_ref(&first));

    keep_picture(folder.path(), &first).unwrap();
    let again = kept();
    assert_eq!(again.len(), 1);
    assert_ne!(again[0], first);
    assert_eq!(fs_err::read(&again[0]).unwrap(), b"first");
}

/// Finder lives in /System/Library/CoreServices (#168).
#[test]
fn finder_resolves_by_name_and_bundle_id() {
    let finder = Some(PathBuf::from("/System/Library/CoreServices/Finder.app"));
    assert_eq!(resolve("Finder"), finder);
    assert_eq!(resolve("finder"), finder);
    assert_eq!(resolve("com.apple.finder"), finder);
    assert_eq!(
        resolve("Calculator"),
        Some(PathBuf::from("/System/Applications/Calculator.app"))
    );
    assert_eq!(resolve("No Such App Anywhere"), None);
}

#[test]
fn bundle_path_extracts_app_appex_and_xpc_bundles() {
    assert_eq!(
        bundle_from_executable_path(
            "/System/Library/ExtensionKit/Extensions/TimeMachineSettings.appex/Contents/MacOS/TimeMachineSettings"
        ),
        Some(PathBuf::from(
            "/System/Library/ExtensionKit/Extensions/TimeMachineSettings.appex"
        ))
    );
    assert_eq!(bundle_from_executable_path("/usr/bin/true"), None);
}

#[test]
fn handles_web_parses_info_plist_in_process() {
    let safari = Path::new("/Applications/Safari.app");
    if safari.join("Contents/Info.plist").exists() {
        assert!(read_handles_web(safari));
    }
    assert!(!read_handles_web(Path::new(
        "/System/Applications/Calculator.app"
    )));
}

#[test]
fn process_watch_and_single_pid_check_match_running_pids() {
    let finder = Path::new("/System/Library/CoreServices/Finder.app");
    let expected = running_pids(finder);
    let mut watch = ProcessWatch::new(finder, None);
    // First tick (full scan) and subsequent incremental ticks must agree.
    assert_eq!(watch.poll_running_pids(), expected);
    assert_eq!(watch.poll_running_pids(), expected);
    if let Some(&pid) = expected.first() {
        assert!(is_bundle_pid_running(pid, finder));
        assert!(!is_bundle_pid_running(
            pid,
            Path::new("/System/Applications/Calculator.app")
        ));
        let mut only_watch = ProcessWatch::new(finder, Some(pid));
        assert_eq!(only_watch.poll_running_pids(), vec![pid]);
    }
}

#[test]
fn process_watch_catches_xpcproxy_exec_failed_pidpath_and_pid_reuse_immediately() {
    use std::collections::HashMap;

    let target = b"/Applications/Demo.app/Contents/MacOS/Demo";
    let mut watch = ProcessWatch::with_wanted(Some(target.to_vec()), None);
    let mut probed = Vec::new();

    let run = |watch: &mut ProcessWatch,
               pids: Vec<i32>,
               paths: &HashMap<i32, Option<&[u8]>>,
               apps: &[i32],
               probed: &mut Vec<i32>| {
        probed.clear();
        watch.poll_with(
            || pids,
            |pid, wanted| {
                probed.push(pid);
                match paths.get(&pid).copied().flatten() {
                    None => PidPathCheck::Failed,
                    Some(p) => classify_pid_path(p, wanted),
                }
            },
            |pid| apps.contains(&pid),
        )
    };

    // Tick 1 (pre-launch): 10 and 20 are unrelated, 15 is an already-running
    // xpcproxy trampoline, and 30 fails proc_pidpath.
    let mut paths: HashMap<i32, Option<&[u8]>> = HashMap::from([
        (10, Some(b"/usr/sbin/syslogd".as_slice())),
        (15, Some(b"/usr/libexec/xpcproxy".as_slice())),
        (20, Some(b"/usr/bin/other".as_slice())),
        (30, None),
    ]);
    assert_eq!(
        run(&mut watch, vec![10, 15, 20, 30], &paths, &[], &mut probed),
        Vec::<i32>::new()
    );
    assert_eq!(probed, vec![10, 15, 20, 30]);

    // Tick 2: new PID 99 spawns as xpcproxy (not yet exec'd into Demo),
    // preexisting PID 15 is still xpcproxy, preexisting PID 20 exits,
    // and PID 30 still fails proc_pidpath.
    paths.insert(99, Some(b"/usr/libexec/xpcproxy".as_slice()));
    assert_eq!(
        run(&mut watch, vec![10, 15, 30, 99], &paths, &[], &mut probed),
        Vec::<i32>::new()
    );
    // Preexisting PID 10 is skipped; 15 (pre-existing xpcproxy), 30 (failed),
    // and 99 (new) are all probed.
    assert_eq!(probed, vec![15, 30, 99]);

    // Tick 3: both 15 (pre-existing xpcproxy) and 99 (post-launch xpcproxy)
    // exec into Demo under the same PIDs; PID 20 is reused by another Demo
    // instance; PID 30 stops failing and matches.
    paths.insert(15, Some(target.as_slice()));
    paths.insert(99, Some(target.as_slice()));
    paths.insert(20, Some(target.as_slice()));
    paths.insert(30, Some(target.as_slice()));
    assert_eq!(
        run(
            &mut watch,
            vec![10, 15, 20, 30, 99],
            &paths,
            &[15, 20, 30, 99],
            &mut probed
        ),
        vec![15, 20, 30, 99]
    );
    // Preexisting PID 10 was still skipped; 15 (pre-existing xpcproxy -> exec),
    // 20 (reused), 30 (previously failed), and 99 (new xpcproxy -> exec)
    // were all caught on the very next tick.
    assert_eq!(probed, vec![15, 20, 30, 99]);
}

#[test]
fn a_process_list_that_is_not_whole_is_read_again() {
    use std::io;
    let own = crate::num::own_pid();

    // Full: some may be missing, so it asks again with more room.
    let mut rooms = Vec::new();
    let list = whole_list(|pids| {
        rooms.push(pids.len());
        let count = pids.len().min(5_000);
        pids[..count].fill(7);
        pids[0] = own;
        Ok(count)
    });
    assert_eq!(list.unwrap().len(), 5_000);
    assert_eq!(rooms, [4_096, 16_384]);

    // A read that fails once, or leaves out this process.
    let mut answers = [
        Err(io::Error::from_raw_os_error(libc::ENOMEM)),
        Ok(vec![1]),
        Ok(vec![1, own, 0]),
    ]
    .into_iter();
    let list = whole_list(|pids| {
        let some: Vec<i32> = answers.next().unwrap()?;
        pids[..some.len()].copy_from_slice(&some);
        Ok(some.len())
    });
    assert_eq!(list.unwrap(), [1, own]);

    // One that never is whole is an error, not an empty Mac.
    let failed = whole_list(|_| Err(io::Error::from_raw_os_error(libc::ENOMEM)));
    assert_eq!(failed.unwrap_err().raw_os_error(), Some(libc::ENOMEM));
    assert!(whole_list(|pids| Ok(pids.len())).is_err());
    assert!(whole_list(|_| Ok(0)).is_err());
}

#[test]
fn every_process_shows_its_program_and_name_or_that_it_is_gone() {
    let own = crate::num::own_pid();
    let (pids, exe) = (
        super::all_process_ids().unwrap(),
        std::env::current_exe().unwrap(),
    );
    assert!(pids.contains(&own) && pids.contains(&1));
    assert_eq!(
        super::executable(own).unwrap(),
        fs_err::canonicalize(&exe).unwrap()
    );
    let name = exe.file_name().unwrap().to_str().unwrap();
    let short = super::short_name(own).unwrap();
    assert!(!short.is_empty() && name.starts_with(&short), "{short}");
    super::process_start(own).unwrap();

    // `launchd` runs as root, whose full record macOS keeps to itself.
    assert_eq!(super::executable(1).unwrap(), Path::new("/sbin/launchd"));
    assert_eq!(super::short_name(1).unwrap(), "launchd");

    // One that exited and that its parent hasn't waited for.
    let mut child = std::process::Command::new("/usr/bin/true").spawn().unwrap();
    let pid = child.id().cast_signed();
    for _ in 0..200 {
        if super::executable(pid).is_err() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let gone = Some(libc::ESRCH);
    assert_eq!(super::executable(pid).unwrap_err().raw_os_error(), gone);
    assert_eq!(super::short_name(pid).unwrap_err().raw_os_error(), gone);
    assert_eq!(super::process_start(pid).unwrap_err().raw_os_error(), gone);
    child.wait().unwrap();
}

#[test]
fn arguments_that_macos_cuts_off_are_not_taken_for_all_of_them() {
    let whole = [&3i32.to_ne_bytes()[..], b"/a/b\0\0\0/a/b\0\0c d\0"].concat();
    let arguments = Some(vec!["/a/b".to_string(), String::new(), "c d".to_string()]);
    assert_eq!(arguments_in(&whole), arguments);
    let with_environment = [&whole[..], b"HOME=/\0"].concat();
    assert_eq!(arguments_in(&with_environment), arguments);
    for end in 0..whole.len() {
        assert_eq!(arguments_in(&whole[..end]), None, "{end}");
    }
}
