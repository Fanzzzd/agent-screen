//! Clicks and presses that never went out, or that went out while the user took over. The "Submit"
//! link navigates, so a press of it that counts as sent retires the numbers of every window.

use super::*;

impl Desk {
    /// Have element presses click, and hold the next one up once it may press.
    fn hold_granted(&self) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (hook, granted, go) = hold_up_once();
        let mut state = self.backend.state.lock();
        state.uia_clicks = true;
        state.uia_granted_hook = Some(hook);
        (granted, go)
    }

    fn press_submit(self: &Arc<Self>) -> std::thread::JoinHandle<Reply> {
        let desk = self.clone();
        std::thread::spawn(move || desk.act(FRONT, SUBMIT, "press"))
    }

    /// Wait until the app is done with the element action nobody waits for any more.
    fn until_done(&self) {
        let deadline = std::time::Instant::now() + WAIT;
        let acting = || {
            self.core
                .elements
                .lock()
                .is_acting(self.backend.as_ref(), FRONT)
        };
        while acting() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
    }

    fn is_pressed(&self) -> bool {
        let id = u64::try_from(self.display).unwrap();
        self.core.registry.lock().displays[&id].pressed.is_some()
    }
}

#[test]
fn a_takeover_between_a_press_and_its_record_lets_go_of_the_button() {
    for handed_back in [true, false] {
        let desk = Desk::open();
        let (hook, posted, go) = hold_up_once();
        desk.backend.state.lock().posted_hook = Some(hook);
        let press = {
            let desk = desk.clone();
            std::thread::spawn(move || desk.call("mouseDown", desk.field()))
        };
        posted.recv_timeout(WAIT).unwrap();
        let id = u64::try_from(desk.display).unwrap();
        desk.core.set_takeover(id, true).unwrap();
        if handed_back {
            desk.core.set_takeover(id, false).unwrap();
        }
        go.send(()).unwrap();
        let why = press.join().unwrap().unwrap_err();
        assert_eq!(why.code, "forbidden", "handed back: {handed_back}: {why}");
        assert!(!desk.is_pressed());
        desk.core.settle_releases();
        let state = desk.backend.state.lock();
        assert_eq!(state.cancelled_presses, [FRONT]);
        assert!(state.holding.is_empty());
    }
}

#[test]
fn a_held_button_does_not_pass_to_the_app_that_got_the_window_number() {
    let desk = Desk::open();
    desk.call("mouseDown", desk.field()).unwrap();
    {
        let mut state = desk.backend.state.lock();
        state.windows[0].pid = 4300;
        let other = r"C:\Program Files\Other\other.exe";
        state.process_names.insert(4300, other.into());
    }
    let why = desk.call("mouseUp", desk.field()).unwrap_err();
    assert_eq!(why.code, "not_found", "{why}");
    assert!(!desk.is_pressed());
    let state = desk.backend.state.lock();
    assert!(state.post_buttons.iter().all(|button| button.4));
}

#[test]
fn input_stops_when_another_app_gets_the_window_number_on_its_way() {
    let desk = Desk::open();
    let (hook, began, go) = hold_up_once();
    desk.backend.state.lock().post_hook = Some(hook);
    let press = {
        let desk = desk.clone();
        std::thread::spawn(move || desk.call("mouseDown", desk.field()))
    };
    began.recv_timeout(WAIT).unwrap();
    {
        // The control under the point still belongs to the app of the window before.
        let mut state = desk.backend.state.lock();
        state.recipient = Some(state.windows[0].pid);
        state.windows[0].pid = 4300;
    }
    go.send(()).unwrap();
    assert_eq!(press.join().unwrap().unwrap_err().code, "forbidden");
    assert!(desk.backend.state.lock().post_buttons.is_empty());
    assert!(!desk.is_pressed());
}

#[test]
fn a_press_that_was_allowed_but_not_posted_keeps_the_numbers() {
    let desk = Desk::open();
    desk.read(FRONT);
    desk.read(BEHIND);
    {
        let mut state = desk.backend.state.lock();
        state.uia_clicks = true;
        state.uia_press_fails = true;
    }
    let why = desk.act(FRONT, SUBMIT, "press").unwrap_err();
    assert_eq!(why.code, "failed", "{why}");
    assert_eq!(desk.actions(), 0);
    desk.type_in(FRONT).unwrap();
    desk.type_in(BEHIND).unwrap();
}

#[test]
fn a_press_that_was_allowed_but_not_posted_in_time_is_not_pending() {
    let desk = Desk::open();
    desk.read(FRONT);
    desk.read(BEHIND);
    let (granted, go) = desk.hold_granted();
    let press = desk.press_submit();
    granted.recv_timeout(WAIT).unwrap();
    // The caller gives up while the press is still inside the app's answer.
    let why = press.join().unwrap().unwrap_err();
    assert_eq!(why.code, "failed", "{why}");
    go.send(()).unwrap();
    desk.until_done();
    assert_eq!(desk.actions(), 0);
    assert!(desk.backend.state.lock().holding.is_empty());
    desk.type_in(BEHIND).unwrap();
}

#[test]
fn a_press_that_is_out_stays_pending_while_its_app_hangs() {
    let desk = Desk::open();
    desk.backend.state.lock().uia_clicks = true;
    desk.read(FRONT);
    desk.read(BEHIND);
    let (pressed, go) = desk.hold_action();
    let press = desk.press_submit();
    pressed.recv_timeout(WAIT).unwrap();
    let late = press.join().unwrap().unwrap();
    assert!(late["note"].as_str().unwrap().contains("still handling"));
    go.send(()).unwrap();
    desk.until_done();
    refused(desk.type_in(BEHIND));
}

#[test]
fn a_control_renamed_after_press_admission_is_not_pressed() {
    let desk = Desk::open();
    desk.button(true);
    desk.read(FRONT);
    desk.read(BEHIND);
    let (granted, go) = desk.hold_granted();
    let press = desk.press_submit();
    granted.recv_timeout(WAIT).unwrap();
    desk.backend
        .state
        .lock()
        .uia_trees
        .get_mut(&FRONT)
        .unwrap()
        .children[SUBMIT - 1]
        .name = "Delete all".into();
    go.send(()).unwrap();
    let why = press.join().unwrap().unwrap_err();
    assert_eq!(why.code, "stale_element", "{why}");
    assert_eq!(desk.actions(), 0);
    assert!(desk.backend.state.lock().holding.is_empty());
    // Press never went out, so other windows keep their numbers.
    desk.type_in(BEHIND).unwrap();
}

#[test]
fn a_classic_list_item_press_excludes_only_its_own_delivery() {
    use agent_screen_model::numbers::Sent;

    let desk = Desk::open();
    {
        let mut state = desk.backend.state.lock();
        state.uia_clicks = true;
        let item = &mut state.uia_trees.get_mut(&FRONT).unwrap().children[SUBMIT - 1];
        item.control_type = 50007; // ListItem (not a named_control; press navigates)
        item.name = "Row 1".into();
        item.patterns.invoke = true;
    }
    desk.read(FRONT);
    // Pre-post validation must not fail against the action's own navigating delivery.
    desk.act(FRONT, SUBMIT, "press").unwrap();
    assert_eq!(desk.actions(), 1);

    // Another concurrent navigating delivery must still reject the list item before press.
    desk.read(FRONT);
    let (granted, go) = desk.hold_granted();
    let press = desk.press_submit();
    granted.recv_timeout(WAIT).unwrap();
    let display = u64::try_from(desk.display).unwrap();
    let other = desk.core.outgoing(display, Sent::Navigate, None);
    go.send(()).unwrap();
    let why = press.join().unwrap().unwrap_err();
    assert_eq!(why.code, "stale_element", "{why}");
    other.withdraw();
    assert_eq!(desk.actions(), 1);
    assert!(desk.backend.state.lock().holding.is_empty());
}
