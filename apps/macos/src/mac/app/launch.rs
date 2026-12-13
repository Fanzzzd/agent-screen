use objc2_app_kit::{NSRunningApplication, NSWorkspace};
use objc2_foundation::NSString;
use std::path::Path;

unsafe extern "C" {
    /// `AECreateAppleEvent` and `AESendMessage`, through the shim.
    safe fn SSSendReopenEvent(pid: i32) -> i32;
}

/// Send `pid` the Reopen Application Apple Event, as a click on its Dock
/// icon does, without activating it (#413). Ok once macOS sent it; the
/// `OSStatus` when it refused, as -1743 where Automation consent applies.
pub(crate) fn send_reopen_event(pid: i32) -> Result<(), i32> {
    crate::mac::catch::note_ours(pid);
    match SSSendReopenEvent(pid) {
        0 => Ok(()),
        err => Err(err),
    }
}

/// Start a new process of the app at `bundle` through LaunchServices, as
/// a Dock click would, on its default profile, opening `url` when given,
/// with `arguments`. LaunchServices starts it, so it is its own
/// responsible process and inherits none of Agent Screen's privacy grants.
/// Waits up to 10 s for LaunchServices to say it opened; an address
/// NSURL can't read opens nothing. Blocks: call it off the main thread.
pub(crate) fn open_new_instance(
    bundle: &Path,
    url: Option<&str>,
    arguments: &[String],
) -> Result<(), String> {
    let app =
        objc2_foundation::NSURL::fileURLWithPath(&NSString::from_str(&bundle.to_string_lossy()));
    let configuration = objc2_app_kit::NSWorkspaceOpenConfiguration::configuration();
    configuration.setCreatesNewApplicationInstance(true);
    configuration.setAddsToRecentItems(false);
    let workspace = NSWorkspace::sharedWorkspace();
    let (tx, rx) = std::sync::mpsc::channel::<Result<(), String>>();
    let done = block2::RcBlock::new(
        move |_: *mut NSRunningApplication, error: *mut objc2_foundation::NSError| {
            // The caller stops listening after its timeout; a late answer has
            // nowhere to go.
            // SAFETY: LaunchServices passes a null error or a valid `NSError`
            // that lives for the duration of this completion handler.
            let failure = unsafe { error.as_ref() };
            tx.send(match failure {
                Some(e) => Err(e.localizedDescription().to_string()),
                None => Ok(()),
            })
            .ok();
        },
    );
    if !arguments.is_empty() {
        // A test's headless stand-in: it takes the URL as an argument, as
        // it may not answer the open event, and never takes the front.
        let arguments: Vec<_> = arguments
            .iter()
            .map(String::as_str)
            .chain(url)
            .map(NSString::from_str)
            .collect();
        configuration.setArguments(&objc2_foundation::NSArray::from_retained_slice(&arguments));
        configuration.setActivates(false);
        workspace.openApplicationAtURL_configuration_completionHandler(
            &app,
            &configuration,
            Some(&done),
        );
    } else if let Some(url) = url {
        let Some(url) = objc2_foundation::NSURL::URLWithString(&NSString::from_str(url)) else {
            return Err(format!("not an address NSURL reads: {url}"));
        };
        let urls = objc2_foundation::NSArray::from_retained_slice(&[url]);
        workspace.openURLs_withApplicationAtURL_configuration_completionHandler(
            &urls,
            &app,
            &configuration,
            Some(&done),
        );
    } else {
        workspace.openApplicationAtURL_configuration_completionHandler(
            &app,
            &configuration,
            Some(&done),
        );
    }
    rx.recv_timeout(std::time::Duration::from_secs(10))
        .unwrap_or_else(|_| Err("LaunchServices didn't answer in 10 s".into()))
}
