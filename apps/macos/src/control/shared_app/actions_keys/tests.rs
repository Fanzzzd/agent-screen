use super::*;
use crate::mac::app_turn::hold;
use crate::mac::input::Forwarder;
use agent_screen_model::app_turn::What;
use agent_screen_model::takeover_end::Takeover;
use std::time::Duration;

type RunFlag = Arc<AtomicBool>;

fn run_on(display: DisplayId) -> (Forwarder, RunFlag, WriteStop) {
    let (display_input, flag) = (Forwarder::for_display(display), RunFlag::default());
    let stop = WriteStop::new(display, &display_input.clone().for_run(Some(&flag)));
    (display_input, flag, stop)
}

#[test]
fn text_stopped_in_the_wait_for_the_turn_says_that_nothing_was_sent() {
    // Names no process on this Mac.
    let pid = i32::MAX - 35;
    for taken_over in [false, true] {
        let (display, flag, stop) = run_on(91);
        let other = hold(pid, 92, What::Keys).unwrap();
        let writes = stop.clone();
        let writing = std::thread::spawn(move || {
            crate::mac::app_turn::bind(91);
            let field = ax::application(pid);
            let written = beside::insert(
                &field,
                "text",
                None,
                &|| writes.stopped(),
                || writes.write(),
                || Ok::<(), ()>(()),
            );
            matches!(written, Ok(Err(WriteError::Stopped)))
        });
        std::thread::sleep(Duration::from_millis(120));
        assert!(!writing.is_finished(), "the other session has the turn");
        if taken_over {
            display.takeover(Takeover { on: true, epoch: 1 });
        } else {
            flag.store(true, Ordering::Release);
        }
        drop(other);
        assert!(writing.join().unwrap());
        assert_eq!(stop.error().sent, Some(false));
    }
}

#[test]
fn a_write_that_went_out_is_never_reported_as_nothing_sent() {
    let (display, flag, stop) = run_on(93);
    let writes = stop.clone();
    writes.write();
    flag.store(true, Ordering::Release);
    // The run ended after the text went in: the caret's write and the
    // checks that give the user's window its focus back go on.
    assert!(!stop.stopped());
    writes.write();
    assert!(!stop.stopped());
    assert_eq!(stop.error().sent, None);
    display.takeover(Takeover { on: true, epoch: 1 });
    writes.write();
    assert!(stop.stopped());
    assert_eq!(stop.error().sent, None);
}

#[test]
fn a_write_refused_by_a_stop_is_no_attempt() {
    let (_, flag, stop) = run_on(94);
    flag.store(true, Ordering::Release);
    stop.write();
    assert!(stop.stopped());
    assert_eq!(stop.error().sent, Some(false));
}
