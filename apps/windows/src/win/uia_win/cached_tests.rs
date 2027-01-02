use super::cached::WholeView;
use super::{UiaError, UiaNode, UiaTreeRead, read_tree, read_window_uia_tree};
use std::cell::Cell;
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::time::{Duration, Instant};
use tempfile::TempDir;
use windows::Win32::Foundation::E_FAIL;
use windows::Win32::UI::Accessibility::IUIAutomationElement;
use windows_sys::Win32::UI::WindowsAndMessaging::FindWindowW;

const EDGE: &str = r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe";
const PAGE: &str = "<input type=password value=secret aria-label=Secret>
<h1>Head</h1><a href='https://example.com/a'>A link</a>
<select size=3><option>One<option selected>Two<option>Three</select>
<select><option>Up<option selected>Down</select>
<input type=checkbox checked aria-label=On><input type=radio aria-label=Pick>
<input type=range value=30 aria-label=Slide><textarea>Long text</textarea>
<input value=fixed readonly><button disabled>Off</button>
<details open><summary>More</summary>Inside</details>
<table><tr><th>H<th>I<tr><td>1<td>2</table><ul><li>x<li>y</ul>
<iframe srcdoc='<button>Framed</button>'></iframe><button>Last</button>";

struct Browser {
    edge: Child,
    _files: TempDir,
}

impl Drop for Browser {
    fn drop(&mut self) {
        Command::new("taskkill")
            .args(["/T", "/F", "/PID", &self.edge.id().to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .ok();
        self.edge.wait().ok();
    }
}

/// Opens the test page in Edge, in a window with this title.
fn open(title: &str) -> Browser {
    let dir = tempfile::tempdir().unwrap();
    let page = dir.path().join("page.html");
    fs_err::write(&page, format!("<title>{title}</title>{PAGE}")).unwrap();
    let edge = Command::new(EDGE)
        .arg(format!("--app={}", page.display()))
        .arg(format!(
            "--user-data-dir={}",
            dir.path().join("user").display()
        ))
        .args(["--no-first-run", "--force-renderer-accessibility"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    Browser { edge, _files: dir }
}

fn window(title: &str) -> Option<u64> {
    let title: Vec<u16> = title.encode_utf16().chain([0]).collect();
    // SAFETY: no class and a NUL-terminated title.
    let found = unsafe { FindWindowW(std::ptr::null(), title.as_ptr()) };
    (!found.is_null()).then_some(found as usize as u64)
}

fn find<'a>(node: &'a UiaNode, name: &str) -> Option<&'a UiaNode> {
    if node.name == name {
        return Some(node);
    }
    node.children.iter().find_map(|child| find(child, name))
}

/// What `read` returns for the test page once all of it shows.
///
/// Edge can replace its first window, leave out a frame, or stop a page that another window
/// covers, so a page that does not show in time gets a new browser.
pub(super) fn on_page<T>(title: &str, mut read: impl FnMut(u64) -> Result<T, String>) -> T {
    let mut why = String::new();
    for _ in 0..4 {
        let _browser = open(title);
        let begun = Instant::now();
        while begun.elapsed() < Duration::from_secs(15) {
            match window(title)
                .ok_or_else(|| "no window".to_owned())
                .and_then(&mut read)
            {
                Ok(done) => return done,
                Err(not_yet) => why = not_yet,
            }
            std::thread::sleep(Duration::from_millis(300));
        }
    }
    panic!("{why}");
}

pub(super) fn shows_all(page: &UiaNode) -> bool {
    find(page, "Last").is_some() && find(page, "Framed").is_some()
}

/// Reads the test page with `read` and element by element, until both agree on all of it.
fn read_both_ways(title: &str, read: impl Fn(u64) -> Result<UiaTreeRead, UiaError>) -> UiaNode {
    on_page(title, |hwnd| {
        let by_element = read_tree(hwnd, |_| WholeView(None)).map_err(|e| e.to_string())?;
        let other = read(hwnd).map_err(|e| e.to_string())?;
        if by_element == other && shows_all(&other.root) {
            return Ok(other.root);
        }
        Err(format!("{by_element:#?}\n{other:#?}"))
    })
}

#[test]
fn a_page_reads_the_same_in_one_call_as_element_by_element() {
    let page = read_both_ways("Agent Screen reads a page", read_window_uia_tree);
    let secret = find(&page, "Secret").unwrap();
    assert!(secret.is_password);
    assert_eq!(secret.value, None);
}

#[test]
fn a_browser_that_refuses_the_one_call_is_asked_once_and_read_element_by_element() {
    let asked = Rc::new(Cell::new(0));
    read_both_ways("Agent Screen is refused a page", |hwnd| {
        asked.set(0);
        let count = Rc::clone(&asked);
        let refuse = move |_: &IUIAutomationElement| {
            count.set(count.get() + 1);
            Err(E_FAIL.into())
        };
        read_tree(hwnd, |_| WholeView(Some(Box::new(refuse))))
    });
    assert_eq!(asked.get(), 1);
}
