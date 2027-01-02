use crate::{out, quoted, sh, sign_step};
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub(super) fn modified(path: &Path) -> Option<std::time::SystemTime> {
    fs_err::metadata(path).and_then(|m| m.modified()).ok()
}

/// A Swift helper from `tools/`, built into target/e2e when its source is
/// newer than the binary.
pub fn tool(name: &str) -> Result<PathBuf> {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tools/{name}.swift"));
    let binary = out().join(name);
    fs_err::create_dir_all(out())?;
    if modified(&binary) < modified(&source) {
        sh(
            "/usr/bin/swiftc",
            &[
                "-O",
                source.to_str().expect("e2e paths are valid UTF-8"),
                "-o",
                binary.to_str().expect("e2e paths are valid UTF-8"),
            ],
        )?;
    }
    Ok(binary)
}

/// Build every Swift helper whose source is newer than its binary, before
/// the countdown, while the sign says the user can keep working. A helper
/// that fails to build fails later, where the script uses it.
pub fn prebuild_tools() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tools");
    let Ok(entries) = fs_err::read_dir(&dir) else {
        return;
    };
    let stale: Vec<String> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "swift"))
        .filter(|p| {
            p.file_stem()
                .is_some_and(|stem| modified(&out().join(stem)) < modified(p))
        })
        .filter_map(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
        .collect();
    if stale.is_empty() {
        return;
    }
    sign_step(
        "building test helpers, you can keep working",
        "正在编译测试工具，可以继续操作",
    );
    for name in stale {
        tool(&name).ok();
    }
}

/// tools/field.swift as an app, so `launch_app` takes it.
pub fn field_app() -> Result<PathBuf> {
    swift_app("field", "Field")
}

/// tools/`tool_name`.swift as an app named `name`, with a bundle id of its
/// own ending in `id`: another app to Agent Screen, for a rule that goes
/// by app.
pub fn tool_app_as(tool_name: &str, name: &str, id: &str) -> Result<PathBuf> {
    swift_app_as(tool_name, name, id)
}

/// tools/login.swift as an app: a native login window.
pub fn login_app() -> Result<PathBuf> {
    swift_app("login", "Login")
}

/// tools/hover.swift as an app: a button that shows while the pointer is over
/// an area, and a native tooltip.
pub fn hover_app() -> Result<PathBuf> {
    swift_app("hover", "Hover")
}

/// tools/twowindows.swift as an app: two windows that count their clicks and
/// hold the text they took.
pub fn two_windows_app() -> Result<PathBuf> {
    swift_app("twowindows", "TwoWindows")
}

/// tools/siblings.swift as an app: two documents that overlap, and a sheet
/// and a dialog on a signal, each counting its clicks.
pub fn siblings_app() -> Result<PathBuf> {
    swift_app("siblings", "Siblings")
}

/// tools/filepanel.swift as an app: a window whose app opens a file panel
/// on a signal.
pub fn file_panel_app() -> Result<PathBuf> {
    swift_app("filepanel", "FilePanel")
}

/// tools/childwindow.swift as an app: a window whose click opens a second
/// window on the main screen, `CHILD_DELAY_MS` later.
pub fn child_window_app() -> Result<PathBuf> {
    swift_app("childwindow", "ChildWindow")
}

/// tools/latewindow.swift as an app: a loading window, then a main window
/// on the main screen seconds later.
pub fn late_window_app() -> Result<PathBuf> {
    swift_app("latewindow", "LateWindow")
}

/// tools/hidclick.swift as an app: a button that takes only a click the
/// HID system reads as held, as a real click is.
pub fn hidclick_app() -> Result<PathBuf> {
    swift_app("hidclick", "HIDClick")
}

/// tools/menuchoice.swift as an app: a closed pop-up button and a combo
/// box whose window title says what they hold and how often a menu opened.
pub fn menu_choice_app() -> Result<PathBuf> {
    swift_app("menuchoice", "MenuChoice")
}

/// tools/notelist.swift as an app: a table with rows to reorder, and a
/// second window that takes a dropped row.
pub fn note_list_app() -> Result<PathBuf> {
    swift_app("notelist", "NoteList")
}

/// Chat rows that read the real pointer at mouse up.
pub fn chat_list_app() -> Result<PathBuf> {
    swift_app("chatlist", "ChatList")
}

/// tools/latedialog.swift as an app: a page whose modal dialog comes up on
/// SIGUSR1.
pub fn late_dialog_app() -> Result<PathBuf> {
    swift_app("latedialog", "LateDialog")
}

/// tools/dropdown.swift as an app: a results list in a window of its own
/// over the main window's rows, closed by any press in another app, as
/// a Qt pop-up is.
pub fn dropdown_app() -> Result<PathBuf> {
    swift_app("dropdown", "Dropdown")
}

/// tools/qtlist.py as an app: a real Qt search box with a list of results,
/// run by `PySide6` from a venv in target/e2e/qtenv. The first call
/// makes the venv with uv and downloads `PySide6` (about 350 MB). None when
/// uv is missing or the download fails, with the reason printed.
pub fn qt_list_app() -> Result<Option<PathBuf>> {
    let env = out().join("qtenv");
    let python = env.join("bin/python");
    let has_qt = |python: &Path| {
        Command::new(python)
            .args(["-I", "-c", "import PySide6.QtWidgets"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    };
    if !has_qt(&python) {
        let Ok(uv) = sh("/usr/bin/which", &["uv"]) else {
            crate::e2e_println!("no uv to make the Qt venv; install it with `brew install uv`");
            return Ok(None);
        };
        let uv = uv.trim().to_string();
        crate::e2e_println!("making target/e2e/qtenv with PySide6, once");
        let made = sh(
            &uv,
            &[
                "venv",
                "-q",
                // tools/qtlaunch.c loads a framework build: uv's own Pythons
                // are none, Homebrew's and python.org's are. Any other is
                // caught below, and the script skips.
                "--python-preference",
                "only-system",
                "-p",
                "3.13",
                env.to_str().expect("e2e paths are valid UTF-8"),
            ],
        )
        .and_then(|_| {
            sh(
                &uv,
                &[
                    "pip",
                    "install",
                    "-q",
                    "-p",
                    python.to_str().expect("e2e paths are valid UTF-8"),
                    "PySide6-Essentials",
                ],
            )
        });
        if let Err(error) = made {
            crate::e2e_println!("could not install PySide6: {error}");
            return Ok(None);
        }
        if !has_qt(&python) {
            crate::e2e_println!("PySide6 installed but doesn't import");
            return Ok(None);
        }
    }
    let tools = Path::new(env!("CARGO_MANIFEST_DIR")).join("tools");
    let script = tools.join("qtlist.py");
    let app = out().join("QtList.app");
    fs_err::remove_dir_all(&app).ok();
    let macos = app.join("Contents/MacOS");
    fs_err::create_dir_all(&macos)?;
    // The bundle's executable is tools/qtlaunch.c, which runs the script
    // with the framework's Python in its own process, so the pid launch_app
    // starts is the app: Homebrew's python starts Python.app as a second
    // process, a shell launcher execs a path launch_app doesn't know, and
    // Python itself stops at the switch launch_app passes every app.
    let paths = sh(
        &python,
        &[
            "-I",
            "-c",
            "import sys, sysconfig; print(sys.base_prefix + '/Python'); print(sysconfig.get_paths()['purelib'])",
        ],
    )?;
    let mut paths = paths.lines();
    let (library, packages) = (
        paths.next().context("no Python library")?,
        paths.next().context("no site-packages")?,
    );
    if !Path::new(library).exists() {
        crate::e2e_println!(
            "the venv's Python is no framework build ({library} is missing); make target/e2e/qtenv with Homebrew's or python.org's 3.13"
        );
        return Ok(None);
    }
    sh(
        "/usr/bin/clang",
        &[
            "-O1",
            &format!("-DPYLIB={}", quoted(library)),
            &format!("-DPYPATH={}", quoted(packages)),
            &format!("-DSCRIPT={}", quoted(&script.display().to_string())),
            tools
                .join("qtlaunch.c")
                .to_str()
                .expect("e2e paths are valid UTF-8"),
            "-o",
            macos
                .join("QtList")
                .to_str()
                .expect("e2e paths are valid UTF-8"),
        ],
    )?;
    fs_err::write(
        app.join("Contents/Info.plist"),
        r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>app.agentscreen.e2e.qtlist</string>
<key>CFBundleExecutable</key><string>QtList</string>
<key>CFBundleName</key><string>QtList</string>
<key>CFBundlePackageType</key><string>APPL</string>
</dict></plist>"#,
    )?;
    sh(
        "/usr/bin/codesign",
        &[
            "--force",
            "--sign",
            "-",
            app.to_str().expect("e2e paths are valid UTF-8"),
        ],
    )?;
    Ok(Some(app))
}

/// tools/watch.swift as an app: buttons that change its window seconds
/// after a press, for `wait_for_change`.
pub fn watch_app() -> Result<PathBuf> {
    swift_app("watch", "Watch")
}

/// tools/websession.swift as an app: a window whose left-half click, or
/// `WEB_SESSION_AUTO_MS` after launch, starts an `ASWebAuthenticationSession`,
/// for which macOS asks the user first (#356).
pub fn web_session_app() -> Result<PathBuf> {
    swift_app("websession", "WebSession")
}

/// tools/filedrag.swift as two apps, `FileSource` and `FileDrop`: a file icon
/// that starts a system drag session, and a view that takes a dropped
/// file. Separate bundle ids, so `launch_app` starts each in its own process.
pub fn file_drag_apps() -> Result<(PathBuf, PathBuf)> {
    Ok((
        swift_app_as("filedrag", "FileSource", "filesource")?,
        swift_app_as("filedrag", "FileDrop", "filedrop")?,
    ))
}

fn swift_app(tool_name: &str, name: &str) -> Result<PathBuf> {
    swift_app_as(tool_name, name, tool_name)
}

/// A tool as an app named `name` with the bundle id ending in `id`.
/// Reuses an existing signed bundle when the helper binary and Info.plist
/// have not changed, avoiding redundant copy and codesign work per script.
fn swift_app_as(tool_name: &str, name: &str, id: &str) -> Result<PathBuf> {
    let src = tool(tool_name)?;
    let app = out().join(format!("{name}.app"));
    let macos = app.join("Contents/MacOS");
    let dst = macos.join(name);
    let plist_path = app.join("Contents/Info.plist");
    let code_resources = app.join("Contents/_CodeSignature/CodeResources");
    let plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>app.agentscreen.e2e.{id}</string>
<key>CFBundleExecutable</key><string>{name}</string>
<key>CFBundleName</key><string>{name}</string>
<key>CFBundlePackageType</key><string>APPL</string>
</dict></plist>"#
    );
    // `codesign` mutates the copied executable to embed its signature, so size
    // differs from `src`; freshness checks timestamps on both the copied binary
    // and the sealed signature manifest against the compiled helper.
    let up_to_date = swift_app_up_to_date(
        modified(&src),
        modified(&dst),
        modified(&code_resources),
        fs_err::read_to_string(&plist_path).ok().as_deref(),
        &plist,
    );
    if up_to_date {
        return Ok(app);
    }
    let sig_dir = app.join("Contents/_CodeSignature");
    if sig_dir.exists() {
        fs_err::remove_dir_all(&sig_dir)?;
    }
    fs_err::create_dir_all(&macos)?;
    fs_err::copy(&src, &dst)?;
    fs_err::write(&plist_path, plist)?;
    if let Err(err) = sh(
        "/usr/bin/codesign",
        &[
            "--force",
            "--sign",
            "-",
            app.to_str().expect("e2e paths are valid UTF-8"),
        ],
    ) {
        fs_err::remove_dir_all(&sig_dir).ok();
        return Err(err);
    }
    Ok(app)
}

fn swift_app_up_to_date(
    src_mtime: Option<std::time::SystemTime>,
    dst_mtime: Option<std::time::SystemTime>,
    signature_mtime: Option<std::time::SystemTime>,
    existing_plist: Option<&str>,
    expected_plist: &str,
) -> bool {
    let (Some(src), Some(dst), Some(sig)) = (src_mtime, dst_mtime, signature_mtime) else {
        return false;
    };
    dst >= src && sig >= src && existing_plist == Some(expected_plist)
}

pub fn probe(args: &[&str]) -> Result<String> {
    sh(tool("probe")?, args)
}

pub fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join(name)
}

/// A small opaque PNG at `path`, for a script that opens a picture in an
/// app.
pub fn write_picture(path: &Path) -> Result<()> {
    let file = fs_err::File::create(path)?;
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), 64, 64);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&[0x80; 64 * 64 * 3])?;
    writer.finish()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn write_picture_makes_a_png_that_decodes() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("picture.png");
        super::write_picture(&path).expect("write");
        let decoder = png::Decoder::new(std::io::BufReader::new(
            fs_err::File::open(&path).expect("open"),
        ));
        let reader = decoder.read_info().expect("a PNG");
        assert_eq!((reader.info().width, reader.info().height), (64, 64));
    }

    #[test]
    fn swift_app_up_to_date_requires_fresh_binary_signature_and_matching_plist() {
        let t0 = std::time::UNIX_EPOCH + std::time::Duration::from_secs(100);
        let t1 = std::time::UNIX_EPOCH + std::time::Duration::from_secs(101);
        let t2 = std::time::UNIX_EPOCH + std::time::Duration::from_secs(102);
        assert!(super::swift_app_up_to_date(
            Some(t0),
            Some(t1),
            Some(t1),
            Some("<plist/>"),
            "<plist/>"
        ));
        assert!(!super::swift_app_up_to_date(
            Some(t2),
            Some(t1),
            Some(t1),
            Some("<plist/>"),
            "<plist/>"
        ));
        assert!(!super::swift_app_up_to_date(
            Some(t0),
            Some(t1),
            None,
            Some("<plist/>"),
            "<plist/>"
        ));
        assert!(!super::swift_app_up_to_date(
            Some(t0),
            Some(t1),
            Some(t1),
            Some("<old/>"),
            "<plist/>"
        ));
    }
}
