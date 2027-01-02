//! Work that shares the input state of another thread, on threads of its own: an attached
//! thread waits for that app without a limit, and shares its keys with it.
use super::Step;
use super::held_button::{OWED, Place, Shown};
use super::reach::thread_of;
use super::shared_input::share_input;
use crate::win::windows::WindowError;
use parking_lot::Mutex;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError, channel};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyboardState, SetKeyboardState,
};

/// How often the caller looks whether `act` asks something.
const SERVE: Duration = Duration::from_millis(1);
pub(super) const ACT_TIMEOUT: Duration = Duration::from_millis(500);

/// Shares the input state of another thread, such as its focus and pressed keys.
pub(super) struct Attached {
    own: u32,
    other: u32,
}

impl Attached {
    pub(super) fn to(hwnd: HWND) -> Option<Self> {
        Self::to_thread(thread_of(hwnd))
    }

    pub(super) fn to_thread(other: u32) -> Option<Self> {
        // SAFETY: attaches this thread, which owns no windows, to the target's input queue.
        unsafe {
            let own = GetCurrentThreadId();
            let attached = AttachThreadInput(own, other, 1) != 0;
            let attached = attached.then(|| Self { own, other })?;
            attached.clear_owed(Shown::clear);
            Some(attached)
        }
    }

    pub(super) const fn thread(&self) -> u32 {
        self.other
    }

    /// A button that `clear` cannot clear stays owed.
    pub(super) fn clear_owed(&self, clear: impl Fn(Shown, &Self) -> bool) {
        let owed: Vec<Shown> = {
            let all = OWED.lock();
            all.iter().map(|owed| owed.shown).collect()
        };
        let here = |shown: &Shown| share_input(shown.thread, self.other);
        for shown in owed.into_iter().filter(here) {
            if clear(shown, self) {
                OWED.lock().retain(|owed| owed.shown != shown);
            }
        }
    }
}

impl Drop for Attached {
    fn drop(&mut self) {
        self.clear_owed(Shown::clear);
        // SAFETY: undoes the attachment made in `to`.
        unsafe { AttachThreadInput(self.own, self.other, 0) };
    }
}

/// Whether the user holds a key or mouse button. Only for when they came to the app: asking
/// clears the record of new presses, which the watch over the front reads.
pub(super) fn is_down(vk: u16) -> bool {
    // SAFETY: reads the state of one key.
    unsafe { GetAsyncKeyState(i32::from(vk)) < 0 }
}

/// Edit the key state that the attached thread reads, which posted messages leave alone.
/// It lasts until something else changes it. False when Windows refuses.
pub(super) fn edit_key_state(_attached: &Attached, edit: impl FnOnce(&mut [u8; 256])) -> bool {
    let mut keys = [0u8; 256];
    // SAFETY: both calls use a 256-byte table, as the API requires.
    unsafe {
        if GetKeyboardState(keys.as_mut_ptr()) == 0 {
            return false;
        }
        edit(&mut keys);
        SetKeyboardState(keys.as_ptr()) != 0
    }
}

/// Run `prepare` and then `act` attached to the thread of `hwnd`, and wait up to `within` for
/// `act`. `check` runs before both, since each wait gives the user time to move on. A step
/// that comes too late ends there. `prepare` gets `None` when Windows refuses to attach.
/// `serve` runs over and over during `act`, which can ask the caller things that way.
pub(super) fn act_attached<T: Send + 'static>(
    hwnd: HWND,
    within: Duration,
    check: impl Fn(Step) -> Result<(), WindowError>,
    prepare: impl FnOnce(Option<&Attached>) -> Result<(), WindowError> + Send + 'static,
    act: impl FnOnce(Option<&Attached>) -> T + Send + 'static,
    serve: impl Fn(),
) -> Result<T, WindowError> {
    let (window, thread) = (hwnd as usize, thread_of(hwnd));
    let leave = reserve(thread, None).ok_or(WindowError::Unresponsive(window as u64))?;
    let (ready, attached) = channel();
    let (go, going) = channel();
    let (done, ended) = channel();
    std::thread::spawn(move || {
        // Dropped last, after the thread has detached.
        let _leave = leave;
        let attached = Attached::to(window as HWND);
        let next = |step| ready.send(step).is_ok() && going.recv().is_ok();
        if next(Ok(())) && next(prepare(attached.as_ref())) {
            done.send(act(attached.as_ref())).ok();
        }
    });
    let step = |next| {
        attached
            .recv_timeout(ACT_TIMEOUT)
            .map_err(|_| WindowError::Unresponsive(window as u64))??;
        check(next)?;
        go.send(()).ok();
        Ok(())
    };
    let acted = step(Step::Check)
        .and_then(|()| step(Step::Act))
        .and_then(|()| {
            let start = Instant::now();
            loop {
                match ended.recv_timeout(SERVE) {
                    Err(RecvTimeoutError::Timeout) if start.elapsed() < within => serve(),
                    acted => return acted.map_err(|_| WindowError::StillActing(window as u64)),
                }
            }
        });
    drop(go);
    acted
}

/// An attachment to `thread`, from before it starts until it has ended. Its thread holds the
/// other end of `gone`.
struct Share {
    thread: u32,
    gone: Receiver<()>,
    shown: Option<Arc<Mutex<Place>>>,
}

static SHARES: Mutex<Vec<Share>> = Mutex::new(Vec::new());

/// Take the only place for an attachment to `thread` and those that share its input. One that ends takes the key state of
/// another with it, so they never overlap. A button that is only shown as held makes room;
/// anything else gets a moment to end. The place is free once the returned sender drops.
pub(super) fn reserve(thread: u32, shown: Option<&Arc<Mutex<Place>>>) -> Option<Sender<()>> {
    let deadline = Instant::now() + ACT_TIMEOUT;
    loop {
        match try_reserve(thread, shown) {
            Ok(leave) => return Some(leave),
            Err(Some(taken)) => taken.lock().make_room(),
            Err(None) => {}
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Fails with the button that has the place, if it is one.
pub(super) fn try_reserve(
    thread: u32,
    shown: Option<&Arc<Mutex<Place>>>,
) -> Result<Sender<()>, Option<Arc<Mutex<Place>>>> {
    let mut shares = SHARES.lock();
    shares.retain(|share| share.gone.try_recv() == Err(TryRecvError::Empty));
    if let Some(taken) = shares
        .iter()
        .find(|share| share_input(share.thread, thread))
    {
        return Err(taken.shown.clone());
    }
    let (leave, gone) = channel();
    shares.push(Share {
        thread,
        gone,
        shown: shown.cloned(),
    });
    Ok(leave)
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::hold::tests::{answer_sent, own_window, read_next};
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::process::{Child, ChildStdout, Command, Stdio};
    use std::ptr::{null, null_mut};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, GWL_EXSTYLE, GetForegroundWindow, SW_SHOW,
        SW_SHOWNOACTIVATE, SetForegroundWindow, SetWindowLongW, ShowWindow, WS_EX_NOACTIVATE,
        WS_POPUP,
    };

    /// Only one test at a time may change the front.
    pub(in super::super) fn with_front(test: impl FnOnce()) {
        static FRONT: Mutex<()> = Mutex::new(());
        let _front = FRONT.lock();
        test();
    }

    /// Bring `hwnd`, a window of this thread or of `UserElsewhere`, to the front until `seen`. Input of other tests
    /// may give the front back meanwhile.
    pub(in super::super) fn go_to(hwnd: HWND, mut seen: impl FnMut() -> bool) {
        let start = Instant::now();
        while !seen() {
            assert!(
                start.elapsed() < ACT_TIMEOUT * 4,
                "nobody saw {hwnd:?} in front, where {:?} is",
                // SAFETY: argument-free query.
                unsafe { GetForegroundWindow() }
            );
            // SAFETY: shows a window whose thread reads its messages.
            unsafe {
                ShowWindow(hwnd, SW_SHOW);
                if GetForegroundWindow() != hwnd {
                    // Windows takes the front only from a thread that shares its input.
                    let _front = Attached::to(GetForegroundWindow());
                    SetForegroundWindow(hwnd);
                }
            }
            answer_sent();
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Tells the process that `UserElsewhere` starts to be one.
    const ELSEWHERE: &str = "AGENT_SCREEN_TEST_USER_ELSEWHERE";
    const USERS_WINDOW: &str = "the user's window is ";

    /// A user who works in another process. Windows brings a window that gets active to the
    /// front when another window of its process is there, so `front_window` cannot stand for the
    /// user of an app that has yet to get its focus.
    pub(in super::super) struct UserElsewhere {
        process: Child,
        /// Open until the process ends, which writes to it.
        _said: BufReader<ChildStdout>,
        window: usize,
    }

    impl UserElsewhere {
        pub(in super::super) fn start() -> Self {
            let (_, tests) = module_path!().split_once("::").unwrap();
            let mut process = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", &format!("{tests}::the_user_elsewhere")])
                .env(ELSEWHERE, "")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let mut said = BufReader::new(process.stdout.take().unwrap());
            let window = said
                .by_ref()
                .lines()
                .map_while(Result::ok)
                .find_map(|line| {
                    let (_, window) = line.split_once(USERS_WINDOW)?;
                    window.parse().ok()
                });
            let user = Self {
                process,
                _said: said,
                window: window.unwrap_or(0),
            };
            assert_ne!(user.window, 0, "the user's process has no window");
            user
        }

        pub(in super::super) fn window(&self) -> HWND {
            self.window as HWND
        }
    }

    impl Drop for UserElsewhere {
        fn drop(&mut self) {
            // It goes on until its input ends.
            drop(self.process.stdin.take());
            self.process.wait().ok();
        }
    }

    /// The process of `UserElsewhere`. A run of the tests skips it.
    #[test]
    fn the_user_elsewhere() {
        if std::env::var_os(ELSEWHERE).is_none() {
            return;
        }
        let window = front_window();
        // Past what the test harness captures.
        writeln!(std::io::stdout(), "{USERS_WINDOW}{}", window as usize).unwrap();
        let input =
            std::thread::spawn(|| std::io::copy(&mut std::io::stdin(), &mut std::io::sink()));
        while !input.is_finished() {
            read_next();
            std::thread::sleep(Duration::from_millis(1));
        }
        // SAFETY: the window belongs to this thread.
        unsafe { DestroyWindow(window) };
    }

    /// Show `hwnd`, which Windows does not bring to the front when the window there goes away.
    pub(in super::super) fn show(hwnd: HWND) {
        // SAFETY: only shows a window of a test and changes its style.
        unsafe {
            SetWindowLongW(hwnd, GWL_EXSTYLE, WS_EX_NOACTIVATE.cast_signed());
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
    }

    /// A hidden window on the desktop, which can come to the front.
    pub(in crate::win) fn front_window() -> HWND {
        let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
        // SAFETY: the class name is nul-terminated and outlives the call.
        unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                null(),
                WS_POPUP,
                0,
                0,
                50,
                50,
                null_mut(),
                null_mut(),
                null_mut(),
                null(),
            )
        }
    }

    pub(in super::super) fn thread_is_free(thread: u32) -> bool {
        let mut shares = SHARES.lock();
        shares.retain(|share| share.gone.try_recv() == Err(TryRecvError::Empty));
        shares.iter().all(|share| share.thread != thread)
    }

    /// How many attachments to `thread` there are.
    pub(in super::super) fn sharing(thread: u32) -> usize {
        let shares = SHARES.lock();
        shares.iter().filter(|share| share.thread == thread).count()
    }

    #[test]
    fn attachments_that_start_together_do_not_overlap() {
        let windows = [own_window() as usize, own_window() as usize];
        let (inside, most) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        std::thread::scope(|scope| {
            for window in windows {
                let (inside, most) = (Arc::clone(&inside), Arc::clone(&most));
                scope.spawn(move || {
                    let act = move |_: Option<&Attached>| {
                        let now = inside.fetch_add(1, Ordering::SeqCst) + 1;
                        most.fetch_max(now, Ordering::SeqCst);
                        std::thread::sleep(Duration::from_millis(100));
                        inside.fetch_sub(1, Ordering::SeqCst);
                    };
                    act_attached(
                        window as HWND,
                        ACT_TIMEOUT,
                        |_| Ok(()),
                        |_| Ok(()),
                        act,
                        || (),
                    )
                    .unwrap();
                });
            }
        });
        assert_eq!(most.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_sibling_control_waits_for_the_attachment_before_it() {
        let (first, second) = (own_window(), own_window());
        let (end, ending) = channel::<()>();
        let slow = act_attached(
            first,
            Duration::from_millis(50),
            |_| Ok(()),
            |_| Ok(()),
            move |_| ending.recv().ok(),
            || (),
        );
        assert!(matches!(slow, Err(WindowError::StillActing(_))));
        let next = || act_attached(second, ACT_TIMEOUT, |_| Ok(()), |_| Ok(()), |_| (), || ());
        assert!(matches!(next(), Err(WindowError::Unresponsive(_))));
        end.send(()).unwrap();
        next().unwrap();
    }
}
