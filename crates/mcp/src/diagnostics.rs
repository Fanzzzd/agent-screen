//! Read-only reports. Only compiled metadata identifies a running process.

use crate::endpoint::{self, Reader, Writer};
use agent_screen_model::diagnostics::{BuildEvidence, Comparison, compare};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::future::Future;
use std::sync::OnceLock;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

pub const REPORT_SCHEMA_VERSION: u32 = 1;
/// The control socket protocol this build speaks, not the MCP protocol: 1
/// before the pipe, 2 with it (ADR 0021).
pub const CONTROL_PROTOCOL_VERSION: u32 = crate::pipe::PIPE_PROTOCOL_VERSION;
const TIMEOUT: Duration = Duration::from_secs(2);
const MAX_REPLY: u64 = 16 * 1024;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BuildIdentity {
    pub package_version: String,
    pub git_revision: Option<String>,
    pub dirty: Option<bool>,
    pub profile: Option<String>,
    pub target: Option<String>,
    pub control_protocol_version: u32,
}

impl BuildIdentity {
    fn evidence(&self) -> BuildEvidence<'_> {
        BuildEvidence {
            package_version: &self.package_version,
            revision: self.git_revision.as_deref(),
            dirty: self.dirty,
            profile: self.profile.as_deref(),
            target: self.target.as_deref(),
            protocol_version: self.control_protocol_version,
        }
    }

    fn valid(&self) -> bool {
        fn token(s: &str) -> bool {
            !s.is_empty()
                && s.len() <= 100
                && s.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b".-+_".contains(&c))
        }
        token(&self.package_version)
            && self
                .git_revision
                .as_ref()
                .is_none_or(|r| r.len() == 40 && r.bytes().all(|c| c.is_ascii_hexdigit()))
            && self.profile.as_deref().is_none_or(token)
            && self.target.as_deref().is_none_or(token)
            && self.control_protocol_version > 0
    }
}

/// The version this build calls itself: a Nightly build's, which
/// release.sh passes as `AGENTSCREEN_VERSION` at build time and stamps into
/// the bundle (ADR 0012), else the crate's `package_version`.
pub fn release_version(package_version: &str) -> String {
    match env!("AGENTSCREEN_STAMPED_VERSION") {
        "" => package_version.to_string(),
        stamped => stamped.to_string(),
    }
}

static REVISION: OnceLock<(&str, &str)> = OnceLock::new();

/// Tells the reports which commit the running app was built from, as
/// `agent_screen_revision` names it. An app calls it first; until
/// then, and in the development pipe, the commit is unknown.
pub fn set_revision(revision: &'static str, dirty: &'static str) {
    REVISION.set((revision, dirty)).ok();
}

pub fn build_identity(package_version: &str) -> BuildIdentity {
    fn known(s: &str) -> Option<String> {
        (s != "unknown").then(|| s.to_string())
    }
    let (revision, dirty) = REVISION.get().copied().unwrap_or(("unknown", "unknown"));
    BuildIdentity {
        package_version: release_version(package_version),
        git_revision: known(revision),
        dirty: match dirty {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        },
        profile: known(env!("AGENTSCREEN_PROFILE")),
        target: known(env!("AGENTSCREEN_TARGET")),
        control_protocol_version: CONTROL_PROTOCOL_VERSION,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProcessIdentity {
    pub build: BuildIdentity,
    /// Bundle metadata on disk cannot establish the loaded process's version.
    pub bundle_version: Option<String>,
    pub bundle_version_status: String,
}

fn process_identity(package_version: &str) -> ProcessIdentity {
    ProcessIdentity {
        build: build_identity(package_version),
        bundle_version: None,
        bundle_version_status: "not_collected".into(),
    }
}

/// The app answers from its own compiled constants, without consulting a file
/// at `current_exe` or a checkout. Called before any session/display routing.
pub fn app_identity(package_version: &str) -> Value {
    json!({
        "report_schema_version": REPORT_SCHEMA_VERSION,
        "build": build_identity(package_version)
    })
}

/// Shared NDJSON dispatcher for the app's additive read-only method. It has
/// no session, display, OS input, filesystem or GUI dependencies.
pub fn control_reply(id: Value, method: &str, package_version: &str) -> Option<Value> {
    (method == crate::protocol::ControlMethod::GetDiagnostics.as_ref()).then(|| {
        let mut reply = json!({ "result": app_identity(package_version) });
        reply["id"] = id;
        reply
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Collector {
    Cli,
    Mcp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AppStatus {
    Available,
    Unavailable,
    Timeout,
    Unsupported,
    Malformed,
    Refused,
}

#[derive(Debug, Serialize)]
pub struct AppReport {
    pub status: AppStatus,
    pub identity: Option<ProcessIdentity>,
    /// Why the app's last displays ended, newest first (#326). Empty from
    /// an app built before it said.
    pub ended_displays: Vec<EndedDisplay>,
    /// The app's displays by class and Universal Control's stored link, in
    /// English (`agent_screen_model::uc::diagnostics_lines`). Empty from an
    /// app built before it said.
    pub displays: Vec<String>,
    /// The update channel the app reads ("stable" or "nightly"). None from
    /// an app built before it said.
    pub update_channel: Option<String>,
    /// Whether every display shares one macOS Space ("Displays have
    /// separate Spaces" off). Recorded only; nothing warns about it. None
    /// from an app built before it said.
    pub shared_spaces: Option<bool>,
}

impl AppReport {
    fn without(status: AppStatus) -> Self {
        Self {
            status,
            identity: None,
            ended_displays: Vec::new(),
            displays: Vec::new(),
            update_channel: None,
            shared_spaces: None,
        }
    }
}

/// One display's end as the app reports it: its id, the reason's tag and
/// the owner's session tag, nothing the user made.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndedDisplay {
    pub display: u32,
    pub reason: String,
    pub session: String,
}

impl EndedDisplay {
    /// Only what the app writes: a known reason and a short session tag.
    fn valid(&self) -> bool {
        agent_screen_model::model::EndReason::from_tag(&self.reason).is_some()
            && self.session.len() <= 48
            && self
                .session
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b':' || b == b'-')
    }
}

/// The app's `displays` lines, dropping any it wouldn't write: printable
/// ASCII, short, and never a UUID.
fn display_lines(result: &Value) -> Vec<String> {
    result
        .get("displays")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .filter(|l| {
                    l.len() <= 160
                        && l.bytes().all(|b| (0x20..0x7f).contains(&b))
                        && !agent_screen_model::uc::uuid_shaped(l)
                })
                .take(16)
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

/// The app's `updateChannel`, only a name it writes.
fn update_channel(result: &Value) -> Option<String> {
    result
        .get("updateChannel")
        .and_then(Value::as_str)
        .and_then(agent_screen_model::update::Channel::parse)
        .map(|c| c.as_str().to_string())
}

/// The app's `sharedSpaces`, only a bool.
fn shared_spaces(result: &Value) -> Option<bool> {
    result.get("sharedSpaces").and_then(Value::as_bool)
}

/// The app's `endedDisplays`, dropping any entry it wouldn't write.
fn ended_displays(result: &Value) -> Vec<EndedDisplay> {
    result
        .get("endedDisplays")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|e| serde_json::from_value::<EndedDisplay>(e.clone()).ok())
                .filter(EndedDisplay::valid)
                .take(16)
                .collect()
        })
        .unwrap_or_default()
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub report_schema_version: u32,
    pub collector: Collector,
    pub local: ProcessIdentity,
    pub mcp_status: &'static str,
    pub app: AppReport,
    pub instance: String,
    pub os: Value,
    pub comparison: &'static str,
    pub guidance: &'static str,
}

impl Report {
    /// Both the CLI and MCP serialize this same report type.
    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).expect("diagnostics report")
    }
}

/// Opens only a short-lived diagnostics connection. Never calls `Control::open`,
/// greets/registers a session, starts the app, or closes a session's connection.
pub async fn collect(collector: Collector, package_version: &str) -> Report {
    collect_with(collector, package_version, endpoint::connect(), TIMEOUT).await
}

async fn collect_with(
    collector: Collector,
    package_version: &str,
    connect: impl Future<Output = std::io::Result<(Reader, Writer)>>,
    timeout: Duration,
) -> Report {
    let app = match tokio::time::timeout(timeout, async {
        let (reader, writer) = connect.await.map_err(|_| AppStatus::Unavailable)?;
        request(reader, writer).await
    })
    .await
    {
        Ok(Ok(report)) => report,
        Ok(Err(status)) => AppReport::without(status),
        Err(_) => AppReport::without(AppStatus::Timeout),
    };
    let local = process_identity(package_version);
    let comparison = match app
        .identity
        .as_ref()
        .map(|a| compare(&local.build.evidence(), &a.build.evidence()))
    {
        Some(Comparison::SameSource) => "same_source_metadata",
        Some(Comparison::Different) => "different",
        _ => "unknown",
    };
    Report {
        report_schema_version: REPORT_SCHEMA_VERSION,
        collector,
        local,
        mcp_status: if collector == Collector::Mcp {
            "collected"
        } else {
            "not_collected"
        },
        app,
        instance: instance_label(endpoint::instance().as_deref()).into(),
        os: json!({"name": std::env::consts::OS, "arch": std::env::consts::ARCH}),
        comparison,
        guidance: "Collect get_diagnostics in the failing MCP session before restarting it. A CLI report does not identify that MCP. After an update, restart that client's MCP connection when its work is safe to end, then collect again. Different builds need review; unknown or dirty builds cannot be verified as matching. Same source metadata does not prove identical binaries or a fix. No restart was performed.",
    }
}

fn instance_label(instance: Option<&str>) -> &'static str {
    match instance {
        None => "default",
        Some("dev") => "dev",
        Some("e2e") => "e2e",
        Some(_) => "custom_redacted",
    }
}

/// Collect and format diagnostics for the CLI and status card without starting the app.
pub fn run_cli(as_json: bool, package_version: &str) -> anyhow::Result<String> {
    let report = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(collect(Collector::Cli, package_version));
    format_cli(
        &report,
        as_json,
        std::env::consts::OS,
        std::env::consts::ARCH,
    )
}

fn format_cli(report: &Report, as_json: bool, os: &str, arch: &str) -> anyhow::Result<String> {
    if as_json {
        return Ok(format!("{}\n", serde_json::to_string_pretty(report)?));
    }
    let app = report
        .app
        .identity
        .as_ref()
        .map(|app| identity_summary(&app.build))
        .unwrap_or_else(|| "identity unknown".into());
    Ok(format!(
        "Agent Screen diagnostics\nCollector: CLI. MCP identity not collected.\nLocal: {}\nApp: {:?}; {}\nInstance: {}\nOS/architecture: {}/{}\nComparison: {}\n\n{}\n\nUse AgentScreen diagnostics --json for the full report.\n",
        identity_summary(&report.local.build),
        report.app.status,
        app,
        report.instance,
        os,
        arch,
        report.comparison,
        report.guidance,
    ))
}

pub fn version(package_version: &str) -> String {
    format!(
        "{}. For bug reports use diagnostics --json or MCP get_diagnostics.",
        identity_summary(&build_identity(package_version))
    )
}

fn identity_summary(build: &BuildIdentity) -> String {
    format!(
        "{} (revision {}, dirty {}, profile {}, target {})",
        build.package_version,
        build.git_revision.as_deref().unwrap_or("unknown"),
        build
            .dirty
            .map(|d| d.to_string())
            .as_deref()
            .unwrap_or("unknown"),
        build.profile.as_deref().unwrap_or("unknown"),
        build.target.as_deref().unwrap_or("unknown"),
    )
}

async fn request(reader: Reader, mut writer: Writer) -> Result<AppReport, AppStatus> {
    let method = crate::protocol::ControlMethod::GetDiagnostics.as_ref();
    let wire = format!("{{\"id\":1,\"method\":\"{method}\",\"params\":{{}}}}\n");
    writer
        .write_all(wire.as_bytes())
        .await
        .map_err(|_| AppStatus::Unavailable)?;
    let mut line = String::new();
    BufReader::new(reader.take(MAX_REPLY))
        .read_line(&mut line)
        .await
        .map_err(|_| AppStatus::Malformed)?;
    if !line.ends_with('\n') || line.len() as u64 >= MAX_REPLY {
        return Err(AppStatus::Malformed);
    }
    let reply: Value = serde_json::from_str(&line).map_err(|_| AppStatus::Malformed)?;
    if reply.get("id") != Some(&json!(1)) {
        return Err(AppStatus::Malformed);
    }
    if let Some(error) = reply.get("error") {
        return Err(
            if error.get("code").and_then(Value::as_str) == Some("invalid")
                && error
                    .get("message")
                    .and_then(Value::as_str)
                    .is_some_and(|m| m == "unknown method getDiagnostics")
            {
                AppStatus::Unsupported
            } else {
                AppStatus::Refused
            },
        );
    }
    let result = reply.get("result").ok_or(AppStatus::Malformed)?;
    let schema = result
        .get("report_schema_version")
        .and_then(Value::as_u64)
        .ok_or(AppStatus::Malformed)?;
    if schema != u64::from(REPORT_SCHEMA_VERSION) {
        return Err(AppStatus::Unsupported);
    }
    // Deserialize only approved fields. Never copy arbitrary response data,
    // errors, paths, window titles, logs or environment variables into reports.
    let build: BuildIdentity =
        serde_json::from_value(result.get("build").cloned().ok_or(AppStatus::Malformed)?)
            .map_err(|_| AppStatus::Malformed)?;
    if !build.valid() {
        return Err(AppStatus::Malformed);
    }
    Ok(AppReport {
        status: AppStatus::Available,
        identity: Some(ProcessIdentity {
            build,
            bundle_version: None,
            bundle_version_status: "not_collected".into(),
        }),
        ended_displays: ended_displays(result),
        displays: display_lines(result),
        update_channel: update_channel(result),
        shared_spaces: shared_spaces(result),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

    async fn test_collect(
        collector: Collector,
        connect: impl Future<Output = std::io::Result<(Reader, Writer)>>,
        timeout: Duration,
    ) -> Report {
        collect_with(collector, env!("CARGO_PKG_VERSION"), connect, timeout).await
    }

    #[tokio::test]
    async fn legacy_absent_malformed_and_timeout_are_safe_reports() {
        async fn reply(bytes: &'static [u8]) -> Report {
            let (client, mut server) = tokio::io::duplex(8192);
            tokio::spawn(async move {
                let mut request = [0; 1024];
                AsyncReadExt::read(&mut server, &mut request).await.unwrap();
                server.write_all(bytes).await.unwrap();
            });
            test_collect(Collector::Cli, async { Ok(ends(client)) }, TIMEOUT).await
        }
        let legacy = reply(b"{\"id\":1,\"error\":{\"code\":\"invalid\",\"message\":\"unknown method getDiagnostics\"}}\n").await;
        assert_eq!(legacy.app.status, AppStatus::Unsupported);
        assert_eq!(legacy.mcp_status, "not_collected");
        assert_eq!(legacy.comparison, "unknown");
        assert_eq!(reply(b"not json\n").await.app.status, AppStatus::Malformed);
        assert_eq!(
            reply(b"{\"id\":1,\"result\":{}}\n").await.app.status,
            AppStatus::Malformed
        );
        let absent = test_collect(
            Collector::Cli,
            async { Err(std::io::Error::from(std::io::ErrorKind::NotFound)) },
            TIMEOUT,
        )
        .await;
        assert_eq!(absent.app.status, AppStatus::Unavailable);
        let timeout = test_collect(
            Collector::Mcp,
            std::future::pending(),
            Duration::from_millis(10),
        )
        .await;
        assert_eq!(timeout.app.status, AppStatus::Timeout);
        let (client, _silent_server) = tokio::io::duplex(8192);
        let timeout = test_collect(
            Collector::Mcp,
            async { Ok(ends(client)) },
            Duration::from_millis(10),
        )
        .await;
        assert_eq!(timeout.app.status, AppStatus::Timeout);
    }

    #[tokio::test]
    async fn report_crosses_ndjson_and_drops_unlisted_fields() {
        // Another test sets it too, which may come between the two reads.
        set_revision(COMMIT, "true");
        let (client, server) = tokio::io::duplex(8192);
        let app = tokio::spawn(async move {
            let (read, mut write) = tokio::io::split(server);
            let mut request = String::new();
            BufReader::new(read).read_line(&mut request).await.unwrap();
            let request: Value = serde_json::from_str(&request).unwrap();
            assert_eq!(request["params"], serde_json::json!({}));
            let mut reply = control_reply(
                request["id"].clone(),
                request["method"].as_str().expect("request method string"),
                env!("CARGO_PKG_VERSION"),
            )
            .expect("control_reply must accept the method sent by diagnostics::request");
            reply["result"]["window_title"] = serde_json::json!("PRIVATE CONTENT");
            reply["result"]["build"]["path"] = serde_json::json!("/Users/private");
            write
                .write_all(format!("{reply}\n").as_bytes())
                .await
                .unwrap();
        });
        let report = test_collect(Collector::Mcp, async { Ok(ends(client)) }, TIMEOUT).await;
        app.await.unwrap();
        assert_eq!(report.app.status, AppStatus::Available);
        assert_eq!(report.collector, Collector::Mcp);
        assert_eq!(report.mcp_status, "collected");
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["report_schema_version"], 1);
        assert_eq!(json["local"]["build"], json["app"]["identity"]["build"]);
        assert!(!json.to_string().contains("PRIVATE"));
        assert!(!json.to_string().contains("/Users/"));
        let mut keys: Vec<_> = json
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "app",
                "collector",
                "comparison",
                "guidance",
                "instance",
                "local",
                "mcp_status",
                "os",
                "report_schema_version"
            ]
        );
    }

    #[test]
    fn display_lines_drop_uuids_and_anything_unprintable() {
        let stuck_line = agent_screen_model::diagnostics::lock_shield_diagnostic_line(
            agent_screen_model::diagnostics::LockShieldState::StuckShield {
                shield_showing: 1,
                lock_ui_showing: 1,
            },
        )
        .unwrap();
        let result = json!({ "displays": [
            "displays: user 1, ours 3, other-instance 0, closet 1, mirror-secondary 0",
            "uc: peer#1 linked to closet display",
            stuck_line,
            "uc: linked to ABCDEF01-2345-6789-ABCD-EF0123456789",
            "uc: 内建",
            7,
        ]});
        assert_eq!(
            display_lines(&result),
            [
                "displays: user 1, ours 3, other-instance 0, closet 1, mirror-secondary 0",
                "uc: peer#1 linked to closet display",
                stuck_line.as_str(),
            ]
        );
        // Even with >15 Universal Control lines, inserting the lock-shield
        // line right after the inventory keeps it inside MCP's 16-line cap (#423).
        let mut capped = vec![
            "displays: user 1, ours 3, other-instance 0, closet 1, mirror-secondary 0".to_string(),
        ];
        for i in 1..=20 {
            capped.push(format!("uc: peer#{i} linked to closet display"));
        }
        agent_screen_model::diagnostics::insert_lock_shield_line(
            &mut capped,
            agent_screen_model::diagnostics::LockShieldState::StuckShield {
                shield_showing: 1,
                lock_ui_showing: 1,
            },
        );
        let kept = display_lines(&json!({ "displays": capped }));
        assert_eq!(kept.len(), 16);
        assert_eq!(kept[1], stuck_line);
        assert!(display_lines(&json!({})).is_empty());
    }

    #[test]
    fn ended_displays_keep_only_ids_reasons_and_session_tags() {
        let result = json!({ "endedDisplays": [
            { "display": 7, "reason": "disconnected", "session": "pipe:1a2b3c4d" },
            { "display": 8, "reason": "end_display", "session": "none" },
            { "display": 9, "reason": "idle", "session": "pipe:1a2b3c4d" },
            { "display": 10, "reason": "end_display", "session": "/Users/x/PRIVATE" },
            { "display": 11, "reason": "end_display" },
            "PRIVATE",
        ]});
        let ends = ended_displays(&result);
        assert_eq!(ends.iter().map(|e| e.display).collect::<Vec<_>>(), [7, 8]);
        assert_eq!(ends[0].reason, "disconnected");
        assert!(ended_displays(&json!({})).is_empty());
    }

    #[test]
    fn update_channel_keeps_only_known_names() {
        let channel = |v: Value| update_channel(&json!({ "updateChannel": v }));
        assert_eq!(channel(json!("nightly")).as_deref(), Some("nightly"));
        assert_eq!(channel(json!("stable")).as_deref(), Some("stable"));
        assert_eq!(channel(json!("/Users/x/PRIVATE")), None);
        assert_eq!(channel(json!(3)), None);
        assert_eq!(update_channel(&json!({})), None);
    }

    #[test]
    fn reports_name_the_commit_the_app_gives() {
        set_revision(COMMIT, "true");
        let build = build_identity("0.2.0");
        assert_eq!(build.git_revision.as_deref(), Some(COMMIT));
        assert_eq!(build.dirty, Some(true));
        assert!(build.valid());
        assert!(version("0.2.0").contains(COMMIT));
    }

    #[test]
    fn shared_spaces_keeps_only_a_bool() {
        let shared = |v: Value| shared_spaces(&json!({ "sharedSpaces": v }));
        assert_eq!(shared(json!(true)), Some(true));
        assert_eq!(shared(json!(false)), Some(false));
        assert_eq!(shared(json!("yes")), None);
        assert_eq!(shared_spaces(&json!({})), None);
    }

    #[test]
    fn a_build_without_a_stamp_names_the_crate_version() {
        if env!("AGENTSCREEN_STAMPED_VERSION").is_empty() {
            assert_eq!(release_version("0.1.49"), "0.1.49");
            assert_eq!(build_identity("0.1.49").package_version, "0.1.49");
        } else {
            assert_eq!(
                release_version("0.1.49"),
                env!("AGENTSCREEN_STAMPED_VERSION")
            );
        }
    }

    fn sample_report() -> Report {
        let build = BuildIdentity {
            package_version: "0.2.0".into(),
            git_revision: Some("0123456789abcdef0123456789abcdef01234567".into()),
            dirty: Some(false),
            profile: Some("release".into()),
            target: Some("aarch64-apple-darwin".into()),
            control_protocol_version: CONTROL_PROTOCOL_VERSION,
        };
        let identity = ProcessIdentity {
            build,
            bundle_version: None,
            bundle_version_status: "not_collected".into(),
        };
        Report {
            report_schema_version: REPORT_SCHEMA_VERSION,
            collector: Collector::Cli,
            local: identity.clone(),
            mcp_status: "not_collected",
            app: AppReport {
                status: AppStatus::Available,
                identity: Some(identity),
                ended_displays: vec![EndedDisplay {
                    display: 7,
                    reason: "end_display".into(),
                    session: "pipe:1a2b3c4d".into(),
                }],
                displays: vec![
                    "displays: user 1, ours 1, other-instance 0, closet 0, mirror-secondary 0"
                        .into(),
                ],
                update_channel: Some("stable".into()),
                shared_spaces: Some(false),
            },
            instance: "default".into(),
            os: json!({"name": "macos", "arch": "aarch64"}),
            comparison: "same_source_metadata",
            guidance: "Collect get_diagnostics in the failing MCP session before restarting it.",
        }
    }

    #[test]
    fn cli_diagnostics_format_snapshots_stay_stable() {
        let report = sample_report();
        let text = format_cli(&report, false, "macos", "aarch64").unwrap();
        insta::assert_snapshot!(text, @r###"
        Agent Screen diagnostics
        Collector: CLI. MCP identity not collected.
        Local: 0.2.0 (revision 0123456789abcdef0123456789abcdef01234567, dirty false, profile release, target aarch64-apple-darwin)
        App: Available; 0.2.0 (revision 0123456789abcdef0123456789abcdef01234567, dirty false, profile release, target aarch64-apple-darwin)
        Instance: default
        OS/architecture: macos/aarch64
        Comparison: same_source_metadata

        Collect get_diagnostics in the failing MCP session before restarting it.

        Use AgentScreen diagnostics --json for the full report.
        "###);
        let json_out = format_cli(&report, true, "macos", "aarch64").unwrap();
        let parsed: Value = serde_json::from_str(&json_out).unwrap();
        insta::with_settings!({ sort_maps => true }, {
            insta::assert_json_snapshot!(parsed, @r###"
            {
              "app": {
                "displays": [
                  "displays: user 1, ours 1, other-instance 0, closet 0, mirror-secondary 0"
                ],
                "ended_displays": [
                  {
                    "display": 7,
                    "reason": "end_display",
                    "session": "pipe:1a2b3c4d"
                  }
                ],
                "identity": {
                  "build": {
                    "control_protocol_version": 2,
                    "dirty": false,
                    "git_revision": "0123456789abcdef0123456789abcdef01234567",
                    "package_version": "0.2.0",
                    "profile": "release",
                    "target": "aarch64-apple-darwin"
                  },
                  "bundle_version": null,
                  "bundle_version_status": "not_collected"
                },
                "shared_spaces": false,
                "status": "available",
                "update_channel": "stable"
              },
              "collector": "cli",
              "comparison": "same_source_metadata",
              "guidance": "Collect get_diagnostics in the failing MCP session before restarting it.",
              "instance": "default",
              "local": {
                "build": {
                  "control_protocol_version": 2,
                  "dirty": false,
                  "git_revision": "0123456789abcdef0123456789abcdef01234567",
                  "package_version": "0.2.0",
                  "profile": "release",
                  "target": "aarch64-apple-darwin"
                },
                "bundle_version": null,
                "bundle_version_status": "not_collected"
              },
              "mcp_status": "not_collected",
              "os": {
                "arch": "aarch64",
                "name": "macos"
              },
              "report_schema_version": 1
            }
            "###);
        });
    }

    fn ends<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static>(
        stream: S,
    ) -> (Reader, Writer) {
        let (r, w) = tokio::io::split(stream);
        (Box::new(r), Box::new(w))
    }
}
