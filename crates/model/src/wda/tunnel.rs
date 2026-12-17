//! `WebDriverAgent` transport rules: the `iproxy` tunnel ledger, the shared
//! localhost WDA port, typing timeouts, and the MJPEG stream's lifecycle.

/// One `iproxy <port>:<device_port> -u <udid>` tunnel an instance started,
/// as its ledger lists it so the next launch can stop it if the run ended
/// without its quit path.
#[cfg(not(test))]
use crate::prelude::*;
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TunnelRecord {
    pub pid: i32,
    pub port: u16,
    pub device_port: u16,
    pub udid: String,
}

impl TunnelRecord {
    /// The record's ledger line: `<pid> <port> <device_port> <udid>`.
    pub fn line(&self) -> String {
        format!(
            "{} {} {} {}",
            self.pid, self.port, self.device_port, self.udid
        )
    }

    fn parse(line: &str) -> Option<Self> {
        let mut fields = line.split_whitespace();
        let record = Self {
            pid: fields.next()?.parse().ok()?,
            port: fields.next()?.parse().ok()?,
            device_port: fields.next()?.parse().ok()?,
            udid: fields.next()?.to_string(),
        };
        fields.next().is_none().then_some(record)
    }
}

/// The records in a tunnel ledger. Lines in any other form (an older
/// pid-only ledger) are skipped: a bare pid is not enough to stop a process.
pub fn parse_tunnel_ledger(text: &str) -> Vec<TunnelRecord> {
    text.lines().filter_map(TunnelRecord::parse).collect()
}

/// Whether `ps -o ppid=,args= -p <pid>` output shows the tunnel `record`
/// lists, orphaned: parent pid 1, an executable named exactly `iproxy`,
/// and the arguments the instance started it with. Anything else (another
/// program, someone's own `iproxy` on a reused pid, a live parent) stays.
pub fn is_leftover_tunnel(record: &TunnelRecord, ps_out: &str) -> bool {
    if record.pid <= 1 || record.udid.is_empty() {
        return false;
    }
    let out = ps_out.trim();
    if out.lines().count() != 1 {
        return false;
    }
    let Some((ppid, args)) = out.split_once(char::is_whitespace) else {
        return false;
    };
    if ppid != "1" {
        return false;
    }
    let tail = format!(" {}:{} -u {}", record.port, record.device_port, record.udid);
    let Some(exe) = args.trim().strip_suffix(&tail) else {
        return false;
    };
    exe == "iproxy" || exe.ends_with("/iproxy")
}

/// Whether `udid` may use an anonymous shared localhost WDA port (8100, 9100
/// or a single-device env override) without a per-UDID tunnel: only when
/// `connected_udids` contains that exact single USB iOS device. Zero devices,
/// multiple devices, or a departing UDID not in `connected_udids` must not
/// use a shared port.
pub fn allow_shared_wda_port(
    connected_udids: &alloc::collections::BTreeSet<String>,
    udid: &str,
) -> bool {
    connected_udids.len() == 1 && connected_udids.contains(udid)
}

/// Client timeout for one `/wda/keys` POST: 10 s plus 1 s per 10 characters,
/// capped at 120 s, so long text isn't retried while WDA is still typing.
pub fn wda_type_timeout(char_count: usize) -> core::time::Duration {
    let secs = (10 + char_count / 10).min(120);
    core::time::Duration::from_secs(secs as u64)
}

/// Longest side of an iPhone USB MJPEG frame for Peek and the cards.
pub const MJPEG_PEEK_DIM: u32 = 420;
/// Longest side of an iPhone USB MJPEG frame for the Viewer (covers 50% scaled
/// iPhone 16 Pro Max `660x1434` at 1:1 with zero extra rescale).
pub const MJPEG_VIEWER_DIM: u32 = 1440;

pub fn mjpeg_max_dim(is_viewer: bool) -> u32 {
    if is_viewer {
        MJPEG_VIEWER_DIM
    } else {
        MJPEG_PEEK_DIM
    }
}

/// What the stream supervisor does with an iPhone USB MJPEG transport.
///
/// Peek <-> Viewer size changes update `max_dim` atomically in place without
/// tearing down or reconnecting the MJPEG socket.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MjpegAction {
    /// Leave the transport (or the polling fallback) as it is.
    Keep,
    /// No transport: start one at `max_dim`.
    Start { max_dim: u32 },
    /// The MJPEG worker exited: drop the transport and back off before the
    /// next start, so a dead port 9100 isn't hammered.
    CleanupAndBackoff,
}

/// Decide the MJPEG transport's next step. `running_dim` is the current decode
/// cap of the installed transport (if any), `thread_ended` whether its worker
/// has exited, and `backoff_elapsed` whether the last failure is old enough to
/// retry.
pub fn mjpeg_action(
    running_dim: Option<u32>,
    thread_ended: bool,
    desired_dim: u32,
    backoff_elapsed: bool,
) -> MjpegAction {
    match running_dim {
        Some(_) if thread_ended => MjpegAction::CleanupAndBackoff,
        Some(_) => MjpegAction::Keep,
        None if backoff_elapsed => MjpegAction::Start {
            max_dim: desired_dim,
        },
        None => MjpegAction::Keep,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_wda_port_only_for_sole_connected_udid() {
        use alloc::collections::BTreeSet;
        let none: BTreeSet<String> = BTreeSet::new();
        let one: BTreeSet<String> = ["A".to_string()].into_iter().collect();
        let two: BTreeSet<String> = ["A".to_string(), "B".to_string()].into_iter().collect();

        assert!(!allow_shared_wda_port(&none, "A"));
        assert!(allow_shared_wda_port(&one, "A"));
        assert!(!allow_shared_wda_port(&one, "B"));
        assert!(!allow_shared_wda_port(&two, "A"));
        assert!(!allow_shared_wda_port(&two, "B"));
    }

    #[test]
    fn wda_type_timeout_scales_with_text_and_caps() {
        use core::time::Duration;
        assert_eq!(wda_type_timeout(0), Duration::from_secs(10));
        assert_eq!(wda_type_timeout(50), Duration::from_secs(15));
        assert_eq!(wda_type_timeout(600), Duration::from_secs(70));
        assert_eq!(wda_type_timeout(5000), Duration::from_secs(120));
        assert!(wda_type_timeout(200) > wda_type_timeout(100));
    }

    #[test]
    fn mjpeg_cold_start_uses_the_surface_size() {
        assert_eq!(mjpeg_max_dim(false), 420);
        assert_eq!(mjpeg_max_dim(true), 1440);
        assert_eq!(
            mjpeg_action(None, false, 420, true),
            MjpegAction::Start { max_dim: 420 }
        );
        assert_eq!(
            mjpeg_action(None, false, 1440, true),
            MjpegAction::Start { max_dim: 1440 }
        );
        assert_eq!(mjpeg_action(None, false, 420, false), MjpegAction::Keep);
    }

    #[test]
    fn mjpeg_keeps_connection_across_peek_and_viewer_size_changes() {
        // Peek <-> Viewer switches update AtomicU32 max_dim in place without reconnecting.
        assert_eq!(
            mjpeg_action(Some(420), false, 1440, false),
            MjpegAction::Keep
        );
        assert_eq!(
            mjpeg_action(Some(1440), false, 420, true),
            MjpegAction::Keep
        );
    }

    #[test]
    fn mjpeg_thread_exit_cleans_up_backs_off_then_restarts() {
        assert_eq!(
            mjpeg_action(Some(420), true, 420, true),
            MjpegAction::CleanupAndBackoff
        );
        assert_eq!(
            mjpeg_action(Some(420), true, 1440, true),
            MjpegAction::CleanupAndBackoff
        );
        assert_eq!(mjpeg_action(None, false, 420, false), MjpegAction::Keep);
        assert_eq!(
            mjpeg_action(None, false, 420, true),
            MjpegAction::Start { max_dim: 420 }
        );
    }

    #[test]
    fn mjpeg_healthy_transport_is_kept() {
        assert_eq!(mjpeg_action(Some(420), false, 420, true), MjpegAction::Keep);
        assert_eq!(
            mjpeg_action(Some(1440), false, 1440, false),
            MjpegAction::Keep
        );
    }

    fn record() -> TunnelRecord {
        TunnelRecord {
            pid: 4242,
            port: 8103,
            device_port: 8100,
            udid: "00008130-00125586187A8D3A".into(),
        }
    }

    #[test]
    fn tunnel_ledger_round_trips_and_skips_bare_pids() {
        let r = record();
        let text = format!("1234\n{}\ngarbage line here x y\n", r.line());
        assert_eq!(parse_tunnel_ledger(&text), vec![r]);
    }

    #[test]
    fn leftover_tunnel_needs_orphan_iproxy_with_our_arguments() {
        let r = record();
        let ours = "    1 /opt/homebrew/bin/iproxy 8103:8100 -u 00008130-00125586187A8D3A";
        assert!(is_leftover_tunnel(&r, ours));
        assert!(is_leftover_tunnel(
            &r,
            "1 /Users/me/My Tools/iproxy 8103:8100 -u 00008130-00125586187A8D3A\n"
        ));
        assert!(is_leftover_tunnel(
            &r,
            "1 iproxy 8103:8100 -u 00008130-00125586187A8D3A"
        ));
        // A live parent: some run still owns it.
        assert!(!is_leftover_tunnel(
            &r,
            "  812 /opt/homebrew/bin/iproxy 8103:8100 -u 00008130-00125586187A8D3A"
        ));
        // Names that merely end in "iproxy".
        for exe in ["/usr/local/bin/cliproxy", "apiproxy", "/opt/x/iproxyd"] {
            let out = format!("1 {exe} 8103:8100 -u 00008130-00125586187A8D3A");
            assert!(!is_leftover_tunnel(&r, &out), "{exe}");
        }
        // The user's own iproxy on a reused pid: other port, phone or extra args.
        for args in [
            "8108:8100 -u 00008130-00125586187A8D3A",
            "8103:9100 -u 00008130-00125586187A8D3A",
            "8103:8100 -u 00008030-AAAAAAAAAAAAAAAA",
            "8103:8100 -u 00008130-00125586187A8D3A --debug",
            "8103:8100 -u 00008130-00125586187A8D3A -n",
        ] {
            let out = format!("1 /opt/homebrew/bin/iproxy {args}");
            assert!(!is_leftover_tunnel(&r, &out), "{args}");
        }
        // No process, or ps output that is not one line.
        assert!(!is_leftover_tunnel(&r, ""));
        assert!(!is_leftover_tunnel(&r, &format!("{ours}\n{ours}")));
        // Never pid 0 or 1.
        for pid in [0, 1, -1] {
            let r = TunnelRecord { pid, ..record() };
            assert!(!is_leftover_tunnel(&r, ours), "{pid}");
        }
    }
}
