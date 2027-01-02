use super::cached::WholeView;
use super::{UiaNode, read_tree, read_window_uia_tree};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use windows_sys::Win32::UI::WindowsAndMessaging::FindWindowW;

const EDGE: &str = r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe";
const TITLE: &str = "Agent Screen reads a page";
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

struct Browser(Child);

impl Drop for Browser {
    fn drop(&mut self) {
        Command::new("taskkill")
            .args(["/T", "/F", "/PID", &self.0.id().to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .ok();
        self.0.wait().ok();
    }
}

fn window() -> Option<u64> {
    let title: Vec<u16> = TITLE.encode_utf16().chain([0]).collect();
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

#[test]
fn a_page_reads_the_same_in_one_call_as_element_by_element() {
    let dir = tempfile::tempdir().unwrap();
    let page = dir.path().join("page.html");
    fs_err::write(&page, format!("<title>{TITLE}</title>{PAGE}")).unwrap();
    let _browser = Browser(
        Command::new(EDGE)
            .arg(format!("--app={}", page.display()))
            .arg(format!(
                "--user-data-dir={}",
                dir.path().join("user").display()
            ))
            .args(["--no-first-run", "--force-renderer-accessibility"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );

    // The page loads meanwhile, so the two reads only count once nothing changed between them.
    let begun = Instant::now();
    loop {
        let reads = window().map(|hwnd| {
            (
                read_tree(hwnd, |_| WholeView(None)).unwrap(),
                read_window_uia_tree(hwnd).unwrap(),
            )
        });
        if let Some((by_element, at_once)) = &reads
            && by_element == at_once
            && find(&at_once.root, "Last").is_some()
            && find(&at_once.root, "Framed").is_some()
        {
            let secret = find(&at_once.root, "Secret").unwrap();
            assert!(secret.is_password);
            assert_eq!(secret.value, None);
            return;
        }
        assert!(
            begun.elapsed() < Duration::from_secs(40),
            "the two reads never agreed: {reads:#?}"
        );
        std::thread::sleep(Duration::from_millis(300));
    }
}
