use super::*;
use crate::mac::catch::Towards;

#[test]
fn activation_and_input_latch_persist_and_invalidate_on_forget_or_pid_reuse() {
    let mut s = ReopenState::default();
    let now = Instant::now();
    let target = WindowTarget {
        pid: 42,
        window_id: 900,
    };

    // Transient activation while watching blocks promotion permanently.
    let w1 = s.begin_watch(42, now);
    s.note_pid_activated(42);
    s.note_pid_activated(99);
    assert_eq!(s.promote_watch(w1, target, None), None);

    // Clean watch promotes to a token; subsequent activation latches forever.
    let w2 = s.begin_watch(42, now);
    let tok = s.promote_watch(w2, target, None).expect("promoted");
    assert_eq!(s.token_for(target), Some(tok));
    assert!(!s.windows[&900].user_took);
    s.note_pid_activated(42);
    s.note_pid_activated(100);
    assert!(s.windows[&900].user_took);

    // Explicit forget (e.g. GUI/MCP Hand Over or Take Back) invalidates token.
    s.forget(900);
    assert_eq!(s.token_for(target), None);

    // User input on window or resolved background click latches permanently,
    // and clicks stamped before a newer watch started do not latch it.
    let w3 = s.begin_watch(42, now);
    let tok3 = s.promote_watch(w3, target, None).expect("promoted");
    let after = now + Duration::from_millis(5);
    s.note_user_input(Towards::Window(901, Some(77)), after);
    assert_eq!(s.pending_clicks, vec![(after, 901)]);
    let newer = now + Duration::from_millis(10);
    let w_newer = s.begin_watch(42, newer);
    s.apply_resolved_clicks(&[(after, 42)]);
    assert!(s.windows[&900].user_took);
    assert!(
        !s.watches[&w_newer].user_took,
        "click before watch start must not latch newer watch"
    );
    s.watches.remove(&w_newer);

    // Stale lookup for a different PID does NOT delete a recycled window's
    // valid token; it simply returns None.
    let reused = WindowTarget {
        pid: 88,
        window_id: 900,
    };
    assert_eq!(s.token_for(reused), None);
    assert_eq!(
        s.token_for(target),
        Some(tok3),
        "read-only PID mismatch must preserve existing window token"
    );

    // Dead window IDs older than `prune_before_token` are pruned on next
    // promotion, while concurrently promoted newer tokens survive an older
    // CG snapshot (#413).
    let snap_watermark = s.next_token;
    let w_concurrent = s.begin_watch(66, now);
    let concurrent = WindowTarget {
        pid: 66,
        window_id: 906,
    };
    let tok_concurrent = s
        .promote_watch(w_concurrent, concurrent, None)
        .expect("promoted concurrent");
    let w5 = s.begin_watch(55, now);
    let other = WindowTarget {
        pid: 55,
        window_id: 905,
    };
    let live = std::collections::HashSet::from([905]);
    let tok5 = s
        .promote_watch(w5, other, Some((&live, snap_watermark)))
        .expect("promoted other");
    assert_ne!(tok3, tok5);
    assert!(!s.windows.contains_key(&900));
    assert_eq!(
        s.token_for(concurrent),
        Some(tok_concurrent),
        "newer concurrently promoted token must survive stale CG snapshot"
    );
    assert_eq!(s.token_for(other), Some(tok5));
}
