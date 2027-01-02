use super::*;

#[test]
fn long_type_text_timeout_covers_full_typing_schedule() {
    let text = "a".repeat(6_000);
    let cmd = InputCommand::TypeText { text };
    assert!(
        cmd.reply_timeout() >= Duration::from_secs(120),
        "6000-char type timeout was {:?}",
        cmd.reply_timeout()
    );
}

#[test]
fn sleep_cancellable_aborts_on_task_cancel_takeover_or_generation_bump() {
    // 1. Per-task cancellation (client disconnect / timeout)
    let task = Arc::new(AtomicBool::new(false));
    let paused = Arc::new(AtomicBool::new(false));
    let generation = Arc::new(AtomicU64::new(0));
    let flag = task.clone();
    let t = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(25));
        flag.store(true, Ordering::Release);
    });
    let cancel = TaskCancel {
        task: &task,
        paused: &paused,
        generation: &generation,
        expected_gen: 0,
        origin: InputOrigin::Agent,
    };
    let start = Instant::now();
    assert!(sleep_cancellable(Duration::from_secs(5), &cancel));
    assert!(start.elapsed() < Duration::from_secs(1));
    t.join().unwrap();

    // 2. Generation bump (Takeover started and ended while queued)
    let task2 = AtomicBool::new(false);
    let paused2 = AtomicBool::new(false);
    let gen2 = AtomicU64::new(1);
    let cancel2 = TaskCancel {
        task: &task2,
        paused: &paused2,
        generation: &gen2,
        expected_gen: 0,
        origin: InputOrigin::Agent,
    };
    assert!(cancel2.is_cancelled());
}

#[test]
fn task_cancel_enforces_agent_vs_user_portal_takeover_gate() {
    let task = AtomicBool::new(false);
    let generation = AtomicU64::new(0);
    let not_paused = AtomicBool::new(false);
    let paused = AtomicBool::new(true);

    let agent_normal = TaskCancel {
        task: &task,
        paused: &not_paused,
        generation: &generation,
        expected_gen: 0,
        origin: InputOrigin::Agent,
    };
    assert!(!agent_normal.is_cancelled());

    let agent_takeover = TaskCancel {
        task: &task,
        paused: &paused,
        generation: &generation,
        expected_gen: 0,
        origin: InputOrigin::Agent,
    };
    assert!(agent_takeover.is_cancelled());

    let portal_no_takeover = TaskCancel {
        task: &task,
        paused: &not_paused,
        generation: &generation,
        expected_gen: 0,
        origin: InputOrigin::UserPortal,
    };
    assert!(portal_no_takeover.is_cancelled());

    let portal_takeover = TaskCancel {
        task: &task,
        paused: &paused,
        generation: &generation,
        expected_gen: 0,
        origin: InputOrigin::UserPortal,
    };
    assert!(!portal_takeover.is_cancelled());
}

#[test]
fn hold_seconds_clamps_non_finite_and_bounds() {
    assert!((clamped_hold_seconds(f64::NAN) - 0.0).abs() < f64::EPSILON);
    assert!((clamped_hold_seconds(-5.0) - 0.0).abs() < f64::EPSILON);
    assert!((clamped_hold_seconds(99.0) - 10.0).abs() < f64::EPSILON);
}

#[test]
fn cancel_guard_marks_flag_unless_disarmed() {
    let flag = Arc::new(AtomicBool::new(false));
    {
        let _guard = CancelGuard {
            flag: flag.clone(),
            disarmed: false,
        };
    }
    assert!(flag.load(Ordering::Acquire));

    let flag2 = Arc::new(AtomicBool::new(false));
    {
        let mut guard = CancelGuard {
            flag: flag2.clone(),
            disarmed: false,
        };
        guard.disarmed = true;
    }
    assert!(!flag2.load(Ordering::Acquire));
}

#[test]
fn only_a_commands_own_presses_are_rolled_back() {
    let mut held = Held::default();
    let left = MouseButton::Left;
    held.button(left, true);
    held.mods = 1;
    assert_eq!(held.own(), [left]);
    assert_eq!(held.mods_to_restore(), Some(0));

    // A click with other modifiers during that hold.
    held.begin();
    assert!(held.own().is_empty());
    held.mods = 4;
    held.button(left, true);
    held.button(MouseButton::Right, true);
    assert_eq!(held.own(), [left, MouseButton::Right]);
    assert_eq!(held.mods_to_restore(), Some(1));
    for button in held.own() {
        held.button(button, false);
    }
    assert!(held.is_down(left));
    assert!(!held.is_down(MouseButton::Right));

    // The button may come up, and then it is nobody's.
    held.begin();
    held.button(left, false);
    assert!(held.own().is_empty() && !held.is_down(left));

    held.button(left, true);
    held.begin();
    held.keep_nothing();
    assert_eq!(held.own(), [left]);
}
