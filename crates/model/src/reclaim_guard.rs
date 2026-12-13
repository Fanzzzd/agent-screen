//! When the `ColorSync` reclaim may run beside other Agent Screen instances
//! (ADR 0009, #489).
//!
//! Reclaim keeps the identities in the machine's `identities` record. An
//! instance saves a new display's identity on its store's thread, and that
//! write may wait seconds for another process's lock or the disk. This
//! instance waits for its own writes before it reads; it can't wait for
//! another's. So reclaim runs only when no other instance is alive: only
//! a live one can have an identity still queued.

/// The control sockets in the state folder that may be another instance's:
/// `control.sock` (the user's app) and `control-<instance>.sock`, except
/// `own`, this process's socket name. `own` is None for a process that
/// listens on none, such as `AgentScreen colorsync reclaim`, for which
/// every instance is another.
pub fn other_sockets<'a>(names: &'a [String], own: Option<&str>) -> Vec<&'a str> {
    names
        .iter()
        .map(String::as_str)
        .filter(|name| is_control_socket(name) && Some(*name) != own)
        .collect()
}

/// `control.sock`, or `control-<instance>.sock` with an instance name the
/// app accepts: letters, digits and `-`.
fn is_control_socket(name: &str) -> bool {
    if name == "control.sock" {
        return true;
    }
    name.strip_prefix("control-")
        .and_then(|rest| rest.strip_suffix(".sock"))
        .is_some_and(|instance| {
            !instance.is_empty()
                && instance
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-')
        })
}

/// What connecting to another instance's control socket found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Probe {
    /// It answered: that instance runs.
    Answered,
    /// No file, or nothing listens: a socket left by an instance that quit.
    Gone,
    /// Any other error: it may run.
    Unknown,
}

/// Why reclaim skips this run, or None when it may run: it runs only
/// when the state folder could be listed (`probes` is Some) and every
/// other instance's socket is gone.
pub fn skip_reason(probes: Option<&[(&str, Probe)]>) -> Option<String> {
    let Some(probes) = probes else {
        return Some("skipped: the state folder can't be listed to find other instances".into());
    };
    let alive: Vec<&str> = probes
        .iter()
        .filter(|(_, probe)| *probe != Probe::Gone)
        .map(|(name, _)| *name)
        .collect();
    (!alive.is_empty()).then(|| {
        format!(
            "skipped: another Agent Screen may be running ({}) and saving a display's identity",
            alive.join(", ")
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(items: &[&str]) -> Vec<String> {
        items.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn other_instances_sockets_leave_out_this_ones_and_other_files() {
        let all = names(&[
            "control.sock",
            "control-e2e.sock",
            "control-e2e.sock.idle",
            "control-e2e.sock.env",
            "control-.sock",
            "control-a_b.sock",
            "browser-e2e.sock",
            "state.sqlite3",
        ]);
        assert_eq!(
            other_sockets(&all, Some("control-e2e.sock")),
            ["control.sock"]
        );
        assert_eq!(
            other_sockets(&all, Some("control.sock")),
            ["control-e2e.sock"]
        );
        // The command line listens on none: the user's app counts too.
        assert_eq!(
            other_sockets(&all, None),
            ["control.sock", "control-e2e.sock"]
        );
    }

    #[test]
    fn reclaim_runs_only_alone() {
        assert_eq!(skip_reason(Some(&[])), None);
        assert_eq!(
            skip_reason(Some(&[("control-dev.sock", Probe::Gone)])),
            None
        );
        let line = skip_reason(Some(&[("control-e2e.sock", Probe::Answered)])).unwrap();
        assert!(line.contains("(control-e2e.sock)"), "{line}");
    }

    #[test]
    fn a_probe_that_can_not_tell_skips_the_run() {
        let probes = [
            ("control.sock", Probe::Gone),
            ("control-e2e.sock", Probe::Unknown),
        ];
        let line = skip_reason(Some(&probes)).unwrap();
        assert!(line.contains("(control-e2e.sock)"), "{line}");
        assert!(skip_reason(None).unwrap().contains("can't be listed"));
    }
}
