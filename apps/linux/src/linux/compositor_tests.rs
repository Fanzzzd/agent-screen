use super::*;

#[test]
fn scope_names_are_unique_and_include_instance_and_pid() {
    let a = scope_unit_name(1);
    let b = scope_unit_name(1);
    assert_ne!(a, b);
    assert!(a.starts_with("agent-screen-"));
    assert!(
        Path::new(&a)
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("scope"))
    );
    assert!(a.contains(&format!("-d1-p{}-", std::process::id())));
}

#[test]
fn launched_pids_roundtrip_filters_mismatched_start_ticks() {
    let dir = tempfile::tempdir().expect("tempdir");
    let self_pid = std::process::id();
    let self_start = proc_start_ticks(self_pid).expect("self /proc stat");
    append_launched_pid(dir.path(), self_pid, self_start);
    // Write a bogus entry for PID 1 with an impossible start time.
    append_launched_pid(dir.path(), 1, u64::MAX);

    let loaded = load_verified_launched_pids(dir.path());
    assert_eq!(loaded.get(&self_pid), Some(&self_start));
    assert!(!loaded.contains_key(&1));
}
