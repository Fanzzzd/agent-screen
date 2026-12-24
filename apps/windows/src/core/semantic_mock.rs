use super::backend::HostBackend;
use crate::win::background::{Gate, PostedInput, Press, Step};
use crate::win::capture::{CaptureCapabilities, CaptureError, CapturedFrame};
use crate::win::ccd::{ActiveDisplay, CcdError, ScreenRect};
use crate::win::input::{DragPath, LoanPermit, UserHandsSnapshot};
use crate::win::sudovda::{
    AdapterLuid, EXPECTED_PROTOCOL, ProtocolVersion, SudoVdaError, VirtualDisplayAddOut,
    VirtualDisplayAddParams, VirtualDisplayWatchdog, WinGuid,
};
use crate::win::uia::{Start, UiaAction, UiaActionOutcome, UiaError, UiaNode, UiaPatterns};
use crate::win::windows::{KeyChord, MouseButton, Placement, WindowError, WindowInfo};
use agent_screen_model::cursor_guard::GuardLayout;
use agent_screen_model::user_activity::Hands;
use parking_lot::Mutex;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

pub(crate) type SendClickCall = (u64, u64, i32, i32, MouseButton, u8, Vec<u16>);
pub(crate) type SendDragCall = (u64, u64, DragPath, Vec<u16>);
pub(crate) type SendScrollCall = (u64, u64, i32, i32, f64, f64, Vec<u16>);

/// When an input action fails.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    BeforeFirstEvent,
    PartWay,
}

#[derive(Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent failure switches of the test double"
)]
pub(crate) struct SemanticState {
    pub(crate) ccd_displays: Vec<ActiveDisplay>,
    added: Vec<(WinGuid, u32)>,
    pub(crate) windows: Vec<WindowInfo>,
    pub(crate) next_target: u32,
    pub(crate) uia_trees: HashMap<u64, UiaNode>,
    pub(crate) uia_actions: Vec<(u64, Vec<i32>, UiaAction)>,
    pub(crate) elevated_pids: HashSet<u32>,
    pub(crate) process_names: HashMap<u32, String>,
    pub(crate) hands: Hands,
    pub(crate) last_input_stamp: Option<u64>,
    pub(crate) post_clicks: Vec<(u64, i32, i32, MouseButton, u8)>,
    pub(crate) post_moves: Vec<(u64, i32, i32)>,
    pub(crate) post_buttons: Vec<(u64, i32, i32, MouseButton, bool)>,
    /// Windows that moved while an app still saw the button as held on them.
    pub(crate) moved_while_held: Vec<u64>,
    pub(crate) cancelled_presses: Vec<u64>,
    /// Where the app moved the control that a button is held on.
    pub(crate) held_in: Option<u64>,
    /// How long an app takes to let go of a button.
    pub(crate) cancel_takes: Duration,
    pub(crate) post_scrolls: Vec<(u64, i32, i32, f64, f64)>,
    pub(crate) scrolls_held: Vec<Option<u64>>,
    pub(crate) holding: BTreeMap<u64, Press>,
    pub(crate) post_drags: Vec<(u64, i32, i32, i32, i32)>,
    pub(crate) post_texts: Vec<(u64, String)>,
    pub(crate) post_keys: Vec<(u64, KeyChord)>,
    pub(crate) loan_targets: Vec<(u32, ScreenRect)>,
    pub(crate) send_clicks: Vec<SendClickCall>,
    pub(crate) send_drags: Vec<SendDragCall>,
    pub(crate) send_scrolls: Vec<SendScrollCall>,
    pub(crate) send_keys: Vec<(u64, u64, KeyChord)>,
    pub(crate) send_hold_keys: Vec<(u64, u64, KeyChord, Duration)>,
    pub(crate) reject_placement: Option<u64>,
    pub(crate) redirect_placement: Option<ScreenRect>,
    pub(crate) unresponsive: Option<u64>,
    pub(crate) hangs_on_move: Option<u64>,
    /// Where a pending move puts the window right after somebody looks at it.
    pub(crate) rolls_back: Option<ScreenRect>,
    pub(crate) queued_moves: Vec<ScreenRect>,
    pub(crate) fail_remove: bool,
    pub(crate) list_windows_hook: Option<Arc<dyn Fn() + Send + Sync>>,
    /// The process whose window takes posted input, when a test embeds one.
    pub(crate) recipient: Option<u32>,
    /// Runs while the policy for `recipient` is looked up.
    pub(crate) recipient_hook: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Runs before each character of a text.
    pub(crate) char_hook: Option<Arc<dyn Fn() + Send + Sync>>,
    pub(crate) post_chars: String,
    pub(crate) post_hook: Option<Arc<dyn Fn() + Send + Sync>>,
    pub(crate) read_tree_hook: Option<Arc<dyn Fn() + Send + Sync>>,
    pub(crate) uia_find_hook: Option<Arc<dyn Fn() + Send + Sync>>,
    pub(crate) uia_act_hook: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Whether element actions click, as they do on classic controls.
    pub(crate) uia_clicks: bool,
    /// Runs between the first change of an element action and its last.
    /// Runs once, during the next look at a window.
    pub(crate) inspect_hook: Option<Arc<dyn Fn() + Send + Sync>>,
    pub(crate) uia_step_hook: Option<Arc<dyn Fn() + Send + Sync>>,
    pub(crate) fail_send_input: bool,
    pub(crate) fail_delivery: Option<Failure>,
    pub(crate) fail_ping: bool,
    pub(crate) fail_probe_driver: bool,
    pub(crate) guard_layouts: Vec<GuardLayout>,
    pub(crate) probe_hands_hook: Option<Arc<dyn Fn() + Send + Sync>>,
}

pub(crate) struct SemanticMockBackend {
    pub(crate) state: Mutex<SemanticState>,
}

impl SemanticMockBackend {
    pub(crate) fn with_primary_and_window() -> Arc<Self> {
        let mut st = SemanticState {
            next_target: 100,
            ..SemanticState::default()
        };
        st.ccd_displays.push(ActiveDisplay {
            adapter_luid: AdapterLuid {
                low_part: 1,
                high_part: 0,
            },
            source_id: 0,
            target_id: 1,
            device_name: r"\\.\DISPLAY1".into(),
            friendly_name: "Primary".into(),
            bounds: ScreenRect::new(0, 0, 2560, 1440),
            primary: true,
            refresh_hz: 60,
        });
        st.windows.push(WindowInfo {
            hwnd: 9001,
            pid: 4200,
            title: "Sample App".into(),
            class_name: "SampleClass".into(),
            bounds: ScreenRect::new(2600, -1000, 1000, 700),
            visible: true,
            minimized: false,
            cloaked: false,
        });
        st.process_names
            .insert(4200, r"C:\Program Files\Sample\sample.exe".into());
        st.uia_trees.insert(9001, sample_uia_tree());
        Arc::new(Self {
            state: Mutex::new(st),
        })
    }

    fn deliver(&self, hwnd: u64) -> Result<(), WindowError> {
        let failure = self.state.lock().fail_delivery;
        failure.map_or(Ok(()), |when| {
            let why = WindowError::InvalidHandle(hwnd);
            Err(match when {
                Failure::BeforeFirstEvent => WindowError::NotSent(Box::new(why)),
                Failure::PartWay => why,
            })
        })
    }

    fn find_node(&self, hwnd: u64, runtime_id: &[i32]) -> Result<UiaNode, UiaError> {
        let st = self.state.lock();
        let root = st.uia_trees.get(&hwnd);
        let root = root.ok_or(UiaError::WindowUnavailable(hwnd))?;
        crate::win::uia::find_node_by_runtime_id(root, runtime_id)
            .cloned()
            .ok_or(UiaError::ElementStale(0))
    }
}

pub(crate) fn sample_uia_tree() -> UiaNode {
    UiaNode {
        runtime_id: vec![1, 0],
        control_type: 50032,
        name: "Sample App".into(),
        value: None,
        bounds: Some(ScreenRect::new(2600, -1000, 1000, 700)),
        enabled: true,
        focused: false,
        is_password: false,
        selected: None,
        patterns: UiaPatterns::default(),
        children: vec![
            UiaNode {
                runtime_id: vec![1, 1],
                control_type: 50000,
                name: "Submit".into(),
                value: None,
                bounds: Some(ScreenRect::new(2660, -940, 80, 30)),
                enabled: true,
                focused: false,
                is_password: false,
                selected: None,
                patterns: UiaPatterns {
                    invoke: true,
                    ..UiaPatterns::default()
                },
                children: vec![],
            },
            UiaNode {
                runtime_id: vec![1, 2],
                control_type: 50025,
                name: "CanvasTile".into(),
                value: None,
                bounds: Some(ScreenRect::new(2800, -900, 100, 40)),
                enabled: true,
                focused: false,
                is_password: false,
                selected: None,
                patterns: UiaPatterns::default(),
                children: vec![],
            },
            UiaNode {
                runtime_id: vec![1, 3],
                control_type: 50004,
                name: "Notes".into(),
                value: Some("hello notes".into()),
                bounds: Some(ScreenRect::new(2660, -860, 300, 40)),
                enabled: true,
                focused: true,
                is_password: false,
                selected: None,
                patterns: UiaPatterns {
                    value: true,
                    text: true,
                    ..UiaPatterns::default()
                },
                children: vec![],
            },
            UiaNode {
                runtime_id: vec![1, 4],
                control_type: 50004,
                name: "Password".into(),
                value: Some("topsecret".into()),
                bounds: Some(ScreenRect::new(2660, -800, 200, 30)),
                enabled: true,
                focused: false,
                is_password: true,
                selected: None,
                patterns: UiaPatterns {
                    value: true,
                    ..UiaPatterns::default()
                },
                children: vec![],
            },
            UiaNode {
                runtime_id: vec![1, 5],
                control_type: 50015,
                name: "Volume".into(),
                value: Some("50".into()),
                bounds: Some(ScreenRect::new(2660, -740, 200, 24)),
                enabled: true,
                focused: false,
                is_password: false,
                selected: None,
                patterns: UiaPatterns::default(),
                children: vec![],
            },
        ],
    }
}

impl HostBackend for SemanticMockBackend {
    fn probe_driver(&self) -> Result<ProtocolVersion, SudoVdaError> {
        if self.state.lock().fail_probe_driver {
            return Err(SudoVdaError::DriverUnavailable);
        }
        Ok(EXPECTED_PROTOCOL)
    }

    fn add_display(
        &self,
        params: &VirtualDisplayAddParams,
    ) -> Result<VirtualDisplayAddOut, SudoVdaError> {
        let mut st = self.state.lock();
        let target_id = st.next_target;
        st.next_target += 1;
        st.added.push((params.monitor_guid, target_id));
        let luid = AdapterLuid {
            low_part: 2,
            high_part: 0,
        };
        let x = 2560 + i32::try_from(target_id.saturating_sub(100) * 2000).unwrap_or(0);
        st.ccd_displays.push(ActiveDisplay {
            adapter_luid: luid,
            source_id: target_id,
            target_id,
            device_name: format!(r"\\.\DISPLAY{target_id}"),
            friendly_name: "AgentScreen".into(),
            bounds: ScreenRect::new(x, 0, params.width, params.height),
            primary: false,
            refresh_hz: 60,
        });
        Ok(VirtualDisplayAddOut {
            adapter_luid: luid,
            target_id,
        })
    }

    fn remove_display(&self, monitor_guid: WinGuid) -> Result<(), SudoVdaError> {
        let mut st = self.state.lock();
        if st.fail_remove {
            return Err(SudoVdaError::DriverUnavailable);
        }
        let removed: Vec<u32> = st
            .added
            .extract_if(.., |(guid, _)| *guid == monitor_guid)
            .map(|(_, target)| target)
            .collect();
        st.ccd_displays.retain(|d| !removed.contains(&d.target_id));
        Ok(())
    }

    fn ping_driver(&self) -> Result<(), SudoVdaError> {
        if self.state.lock().fail_ping {
            return Err(SudoVdaError::DriverUnavailable);
        }
        Ok(())
    }

    fn watchdog_config(&self) -> Result<VirtualDisplayWatchdog, SudoVdaError> {
        Ok(VirtualDisplayWatchdog {
            timeout: 15,
            countdown: 5,
        })
    }

    fn query_active_displays(&self) -> Result<Vec<ActiveDisplay>, CcdError> {
        Ok(self.state.lock().ccd_displays.clone())
    }

    fn set_display_position(
        &self,
        adapter_luid: AdapterLuid,
        target_id: u32,
        x: i32,
        y: i32,
    ) -> Result<(), CcdError> {
        let mut st = self.state.lock();
        let disp = st
            .ccd_displays
            .iter_mut()
            .find(|d| d.adapter_luid == adapter_luid && d.target_id == target_id)
            .ok_or(CcdError::NotFound {
                adapter_luid,
                target_id,
            })?;
        disp.bounds.x = x;
        disp.bounds.y = y;
        Ok(())
    }

    fn list_windows(&self) -> Result<Vec<WindowInfo>, WindowError> {
        let mut windows = self.state.lock().windows.clone();
        windows.retain(|w| w.visible && !w.cloaked);
        let hook = self.state.lock().list_windows_hook.clone();
        if let Some(hook) = hook {
            hook();
        }
        Ok(windows)
    }

    fn place_window_no_activate(
        &self,
        hwnd: u64,
        target: ScreenRect,
    ) -> Result<Placement, WindowError> {
        let mut st = self.state.lock();
        if st.holding.contains_key(&hwnd) {
            st.moved_while_held.push(hwnd);
        }
        if st.unresponsive == Some(hwnd) {
            return Err(WindowError::Unresponsive(hwnd));
        }
        if st.hangs_on_move == Some(hwnd) {
            st.unresponsive = Some(hwnd);
            st.queued_moves.push(target);
            return Ok(Placement::Queued);
        }
        if st.reject_placement == Some(hwnd) {
            return Ok(Placement::Done);
        }
        if let Some(win) = st.windows.iter_mut().find(|w| w.hwnd == hwnd) {
            win.bounds = target;
            Ok(Placement::Done)
        } else {
            Err(WindowError::InvalidHandle(hwnd))
        }
    }

    fn is_moving(&self, hwnd: u64) -> bool {
        let st = self.state.lock();
        st.unresponsive == Some(hwnd) && !st.queued_moves.is_empty()
    }

    fn inspect_window(&self, hwnd: u64) -> Option<WindowInfo> {
        let hook = self.state.lock().inspect_hook.take();
        if let Some(hook) = hook {
            hook();
        }
        let mut st = self.state.lock();
        let seen = st.windows.iter().find(|w| w.hwnd == hwnd).cloned();
        if seen.is_some()
            && let Some(back) = st.rolls_back.take()
        {
            st.unresponsive = None;
            st.queued_moves.clear();
            for w in st.windows.iter_mut().filter(|w| w.hwnd == hwnd) {
                w.bounds = back;
            }
        }
        seen
    }

    fn return_window(&self, hwnd: u64, target: ScreenRect) -> Result<Placement, WindowError> {
        let mut st = self.state.lock();
        if st.holding.contains_key(&hwnd) {
            st.moved_while_held.push(hwnd);
        }
        if st.unresponsive == Some(hwnd) {
            st.queued_moves.push(target);
            return Ok(Placement::Queued);
        }
        if st.reject_placement == Some(hwnd) {
            return Ok(Placement::Done);
        }
        let redirect = st.redirect_placement;
        let window = st.windows.iter_mut().find(|w| w.hwnd == hwnd);
        window.ok_or(WindowError::InvalidHandle(hwnd))?.bounds = redirect.unwrap_or(target);
        Ok(Placement::Done)
    }

    fn post_input(
        &self,
        hwnd: u64,
        input: &PostedInput<'_>,
        gate: Gate<'_>,
    ) -> Result<(), WindowError> {
        let hook = self.state.lock().post_hook.clone();
        if let Some(hook) = hook {
            hook();
        }
        let pid = {
            let state = self.state.lock();
            let owner = || state.windows.iter().find(|w| w.hwnd == hwnd).map(|w| w.pid);
            state.recipient.or_else(owner)
        };
        let pid = pid.ok_or(WindowError::InvalidHandle(hwnd))?;
        let unsent = |why| WindowError::NotSent(Box::new(why));
        gate(pid).map_err(unsent)?;
        self.deliver(hwnd)?;
        if let PostedInput::Text(text) = *input {
            for (nth, typed) in text.chars().enumerate() {
                let hook = self.state.lock().char_hook.clone();
                if let Some(hook) = hook {
                    hook();
                }
                gate(pid).map_err(|why| if nth == 0 { unsent(why) } else { why })?;
                self.state.lock().post_chars.push(typed);
            }
        }
        let mut state = self.state.lock();
        match *input {
            PostedInput::Click {
                at: (x, y),
                button,
                count,
            } => state.post_clicks.push((hwnd, x, y, button, count)),
            PostedInput::Button {
                at: (x, y),
                button,
                down,
                press,
            } => {
                if down {
                    state.holding.insert(hwnd, press);
                } else if state.holding.remove(&hwnd) != Some(press) {
                    return Err(WindowError::MovedAway(hwnd));
                }
                state.post_buttons.push((hwnd, x, y, button, down));
            }
            PostedInput::Move { at: (x, y), .. } => state.post_moves.push((hwnd, x, y)),
            PostedInput::Scroll {
                at: (x, y),
                delta: (dx, dy),
                held,
            } => {
                state.post_scrolls.push((hwnd, x, y, dx, dy));
                state.scrolls_held.push(held.map(|(window, _)| window));
            }
            PostedInput::Drag { from, to } => {
                state.post_drags.push((hwnd, from.0, from.1, to.0, to.1));
            }
            PostedInput::Text(text) => state.post_texts.push((hwnd, text.to_owned())),
            PostedInput::Keys(chord) => state.post_keys.push((hwnd, chord.clone())),
        }
        drop(state);
        Ok(())
    }

    fn capture_display(&self, bounds: ScreenRect) -> Result<CapturedFrame, CaptureError> {
        let w = bounds.width.min(64);
        let h = bounds.height.min(64);
        Ok(CapturedFrame {
            width: w,
            height: h,
            bgra: vec![0x80; (w * h * 4) as usize],
        })
    }

    fn capture_capabilities(&self) -> CaptureCapabilities {
        CaptureCapabilities {
            wgc_supported: true,
            d3d11_available: true,
            detail: "mock".into(),
        }
    }

    fn held_in(&self, hwnd: u64, press: Press) -> Option<u64> {
        let state = self.state.lock();
        let held = state.holding.get(&hwnd) == Some(&press);
        state.held_in.filter(|_| held)
    }

    fn cancel_press(&self, hwnd: u64, press: Press) {
        let takes = self.state.lock().cancel_takes;
        std::thread::sleep(takes);
        let mut state = self.state.lock();
        if state.holding.get(&hwnd) == Some(&press) {
            state.holding.remove(&hwnd);
            state.cancelled_presses.push(hwnd);
        }
    }

    fn send_input_click(
        &self,
        permit: &LoanPermit,
        hwnd: u64,
        screen_x: i32,
        screen_y: i32,
        button: MouseButton,
        count: u8,
        modifier_vks: &[u16],
    ) -> Result<(), WindowError> {
        self.deliver(hwnd)?;
        let mut st = self.state.lock();
        if st.fail_send_input {
            return Err(WindowError::InvalidHandle(hwnd));
        }
        st.loan_targets.extend(permit.target());
        st.send_clicks.push((
            permit.request_id(),
            hwnd,
            screen_x,
            screen_y,
            button,
            count,
            modifier_vks.to_vec(),
        ));
        Ok(())
    }

    fn send_input_drag(
        &self,
        permit: &LoanPermit,
        hwnd: u64,
        path: DragPath,
        modifier_vks: &[u16],
    ) -> Result<(), WindowError> {
        self.deliver(hwnd)?;
        self.state
            .lock()
            .send_drags
            .push((permit.request_id(), hwnd, path, modifier_vks.to_vec()));
        Ok(())
    }

    fn send_input_scroll(
        &self,
        permit: &LoanPermit,
        hwnd: u64,
        screen_x: i32,
        screen_y: i32,
        delta_x: f64,
        delta_y: f64,
        modifier_vks: &[u16],
    ) -> Result<(), WindowError> {
        self.deliver(hwnd)?;
        self.state.lock().send_scrolls.push((
            permit.request_id(),
            hwnd,
            screen_x,
            screen_y,
            delta_x,
            delta_y,
            modifier_vks.to_vec(),
        ));
        Ok(())
    }

    fn send_input_key_chord(
        &self,
        permit: &LoanPermit,
        hwnd: u64,
        chord: &KeyChord,
    ) -> Result<(), WindowError> {
        self.deliver(hwnd)?;
        self.state
            .lock()
            .send_keys
            .push((permit.request_id(), hwnd, chord.clone()));
        Ok(())
    }

    fn send_input_hold_key(
        &self,
        permit: &LoanPermit,
        hwnd: u64,
        chord: &KeyChord,
        duration: Duration,
    ) -> Result<(), WindowError> {
        self.deliver(hwnd)?;
        self.state
            .lock()
            .send_hold_keys
            .push((permit.request_id(), hwnd, chord.clone(), duration));
        Ok(())
    }

    fn read_window_uia_tree(&self, hwnd: u64) -> Result<crate::win::uia::UiaTreeRead, UiaError> {
        let hook = self.state.lock().read_tree_hook.clone();
        if let Some(hook) = hook {
            hook();
        }
        self.state
            .lock()
            .uia_trees
            .get(&hwnd)
            .cloned()
            .map(crate::win::uia::UiaTreeRead::complete)
            .ok_or(UiaError::WindowUnavailable(hwnd))
    }

    fn perform_uia_action(
        &self,
        hwnd: u64,
        runtime_id: &[i32],
        action: &UiaAction,
        unrestricted: bool,
        start: Start<'_>,
    ) -> Result<UiaActionOutcome, UiaError> {
        let (find, act, step, clicks) = {
            let st = self.state.lock();
            (
                st.uia_find_hook.clone(),
                st.uia_act_hook.clone(),
                st.uia_step_hook.clone(),
                st.uia_clicks && *action == UiaAction::Press,
            )
        };
        let find = || {
            if let Some(find) = &find {
                find();
            }
        };
        let ask = |step| {
            let seen = !matches!(step, Step::Write | Step::LetGo);
            let node = seen.then(|| self.find_node(hwnd, runtime_id)).transpose()?;
            start(
                step,
                node.as_ref().map(|n| (n.control_type, n.name.as_str())),
            )
        };
        find();
        let node = self.find_node(hwnd, runtime_id)?;
        if matches!(action, UiaAction::Press) && !node.patterns.invoke {
            return Err(UiaError::UnsupportedAction("no Invoke pattern".into()));
        }
        ask(Step::Check)?;
        let press = Press::next();
        match action {
            UiaAction::ReadText => {}
            UiaAction::InsertText(text) => {
                crate::win::uia::extended(text, ask, || {
                    find();
                    Ok(String::new())
                })?;
            }
            _ if clicks => {
                ask(Step::Press(press))?;
                self.state.lock().holding.insert(hwnd, press);
            }
            _ => ask(Step::Act)?,
        }
        if let Some(act) = act {
            act();
        }
        if clicks {
            // As for a posted click, the app answers before the button comes up.
            let up = ask(Step::Check);
            if up.is_err() {
                self.cancel_press(hwnd, press);
            }
            self.state.lock().holding.remove(&hwnd);
            ask(Step::LetGo)?;
            up?;
        }
        if let Some(step) = step {
            step();
            ask(Step::Act)?;
        }
        let mut st = self.state.lock();
        if node.is_password
            && !unrestricted
            && matches!(
                action,
                UiaAction::ReadText | UiaAction::SetValue(_) | UiaAction::InsertText(_)
            )
        {
            return Err(UiaError::PasswordProtected);
        }
        st.uia_actions
            .push((hwnd, runtime_id.to_vec(), action.clone()));
        match action {
            UiaAction::Press => {
                if node.patterns.invoke {
                    Ok(UiaActionOutcome::Done)
                } else {
                    Err(UiaError::UnsupportedAction("no Invoke pattern".into()))
                }
            }
            UiaAction::ReadText => Ok(UiaActionOutcome::ReadText {
                text: node.value,
                selected: Some("notes".into()),
            }),
            UiaAction::Increment | UiaAction::Decrement => {
                if node.patterns.range_value {
                    Ok(UiaActionOutcome::Done)
                } else {
                    Err(UiaError::UnsupportedAction("no RangeValuePattern".into()))
                }
            }
            _ => Ok(UiaActionOutcome::Done),
        }
    }

    fn is_process_elevated(&self, pid: u32) -> Result<bool, WindowError> {
        Ok(self.state.lock().elevated_pids.contains(&pid))
    }

    fn process_image_name(&self, pid: u32) -> Option<String> {
        let state = self.state.lock();
        let hook = state.recipient_hook.clone();
        let hook = hook.filter(|_| state.recipient == Some(pid));
        drop(state);
        if let Some(hook) = hook {
            hook();
        }
        self.state.lock().process_names.get(&pid).cloned()
    }

    fn probe_user_hands(&self, unrestricted: bool) -> UserHandsSnapshot {
        let hook = self.state.lock().probe_hands_hook.take();
        if let Some(hook) = hook {
            hook();
        }
        let st = self.state.lock();
        let mut h = st.hands;
        h.unrestricted = unrestricted;
        UserHandsSnapshot {
            hands: h,
            last_input_stamp: st.last_input_stamp,
        }
    }

    fn update_cursor_guard(&self, layout: GuardLayout) {
        self.state.lock().guard_layouts.push(layout);
    }

    fn ccd_poll_interval(&self) -> Duration {
        Duration::ZERO
    }

    fn settle_poll_interval(&self) -> Duration {
        Duration::ZERO
    }
}
