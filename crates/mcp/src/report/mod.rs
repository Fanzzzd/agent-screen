//! `report_issue`: an agent reports an Agent Screen bug itself (ADR 0024).
//!
//! The host redacts the agent's report with the app's facts added
//! (`agent_screen_model::report`) and hands it to a `Sender`. The form
//! sender puts it on the menu bar's Bug Report Card, where the user reads it
//! and opens the prefilled GitHub form with a click. Once the user has opened
//! a report, later ones first check GitHub's public issues for the same
//! failure. The relay sender, for a service the owner may run later, is off.

use crate::control::{Control, ControlError, Object};
use crate::protocol::{ControlMethod, FileReportRequest, ReportContextRequest};
use crate::session::Session;
use agent_screen_model::report::{self as model, Draft, Facts, Found, Redactor, Report, Verdict};
use serde_json::{Value, json};
use std::fmt::Write as _;
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// The client as `initialize` named it, or the request's `_meta` for a
/// client on MCP 2026-07-28.
#[derive(Debug, Clone, Default)]
pub struct ClientInfo {
    pub name: Option<String>,
    pub version: Option<String>,
}

// MARK: GitHub's public API

/// Result of searching GitHub's public issues for a report fingerprint.
#[derive(Debug, Clone, PartialEq)]
pub enum SearchOutcome {
    /// Search succeeded and returned these matching issues (possibly empty).
    Found(Vec<Found>),
    /// Search hit GitHub's unauthenticated rate limit (403/429).
    RateLimited,
    /// Search could not complete (transport failure, HTTP error, or unreadable JSON).
    Unavailable(String),
}

impl SearchOutcome {
    pub fn issues(&self) -> &[Found] {
        match self {
            Self::Found(found) => found,
            Self::RateLimited | Self::Unavailable(_) => &[],
        }
    }

    pub fn error_summary(&self) -> Option<&str> {
        match self {
            Self::Found(_) => None,
            Self::RateLimited => Some("GitHub's rate limit for unauthenticated searches"),
            Self::Unavailable(reason) => Some(reason.as_str()),
        }
    }
}

/// Result of reading GitHub's latest release endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReleaseOutcome {
    /// Latest published release tag with any leading `v` stripped.
    Latest(String),
    /// The repository has no published release (`404`).
    NonePublished,
    /// Release lookup hit GitHub's unauthenticated rate limit (403/429).
    RateLimited,
    /// Release lookup could not complete (transport failure, HTTP error, or unreadable JSON).
    Unavailable(String),
}

impl ReleaseOutcome {
    pub fn version(&self) -> Option<&str> {
        match self {
            Self::Latest(version) => Some(version.as_str()),
            Self::NonePublished | Self::RateLimited | Self::Unavailable(_) => None,
        }
    }

    pub fn error_summary(&self) -> Option<&str> {
        match self {
            Self::Latest(_) | Self::NonePublished => None,
            Self::RateLimited => Some("GitHub's rate limit for unauthenticated requests"),
            Self::Unavailable(reason) => Some(reason.as_str()),
        }
    }

    pub fn is_unavailable(&self) -> bool {
        matches!(self, Self::RateLimited | Self::Unavailable(_))
    }
}

#[derive(Debug, Clone, PartialEq)]
struct LookupOutcome {
    search: SearchOutcome,
    release: ReleaseOutcome,
}

impl LookupOutcome {
    fn duplicate_check_status(&self) -> String {
        match (self.search.error_summary(), self.release.error_summary()) {
            (None, None) => "checked".to_string(),
            (Some(search_err), None) => format!("unavailable: {search_err}"),
            (None, Some(release_err)) => {
                format!("unavailable: release check failed: {release_err}")
            }
            (Some(search_err), Some(release_err)) if search_err == release_err => {
                format!("unavailable: {search_err}")
            }
            (Some(search_err), Some(release_err)) => {
                format!("unavailable: search: {search_err}; release: {release_err}")
            }
        }
    }
}

/// Reads GitHub's public issues and releases, unauthenticated. GitHub allows
/// 10 searches a minute this way, which is plenty for bug reports.
pub struct GitHub {
    api: String,
}

const API: &str = "https://api.github.com";
const TIMEOUT: Duration = Duration::from_secs(6);

impl GitHub {
    /// The real API. A debug build on the e2e instance reads
    /// `AGENTSCREEN_GITHUB_API` instead, for a test's mock server.
    pub fn new() -> Self {
        let test = cfg!(debug_assertions) && crate::endpoint::instance().as_deref() == Some("e2e");
        let api = std::env::var("AGENTSCREEN_GITHUB_API")
            .ok()
            .filter(|_| test)
            .unwrap_or_else(|| API.into());
        Self::at(api)
    }

    pub fn at(api: impl Into<String>) -> Self {
        Self { api: api.into() }
    }

    async fn get_raw(&self, path: &str) -> Result<(u16, String), String> {
        let url = format!("{}{path}", self.api.trim_end_matches('/'));
        curl(&url, None).await
    }

    /// Issues, open or closed, with the report's fingerprint.
    pub async fn search(&self, fingerprint: &str) -> SearchOutcome {
        let query = model::encode(&model::search_query(fingerprint));
        match self
            .get_raw(&format!("/search/issues?q={query}&per_page=10"))
            .await
        {
            Ok((200, body)) => match serde_json::from_str::<Value>(&body) {
                Ok(reply) => SearchOutcome::Found(model::parse_search(&reply)),
                Err(e) => SearchOutcome::Unavailable(format!("GitHub sent unreadable JSON: {e}")),
            },
            Ok((403 | 429, _)) => SearchOutcome::RateLimited,
            Ok((other, _)) => SearchOutcome::Unavailable(format!("GitHub answered {other}")),
            Err(error) => SearchOutcome::Unavailable(error),
        }
    }

    /// The latest release's version, distinct from no release published or lookup errors.
    pub async fn latest_release(&self) -> ReleaseOutcome {
        match self
            .get_raw(&format!("/repos/{}/releases/latest", model::REPO))
            .await
        {
            Ok((200, body)) => match serde_json::from_str::<Value>(&body) {
                Ok(reply) => match reply
                    .get("tag_name")
                    .and_then(Value::as_str)
                    .map(|tag| tag.trim_start_matches('v').trim())
                    .filter(|tag| !tag.is_empty())
                {
                    Some(version) => ReleaseOutcome::Latest(version.to_string()),
                    None => ReleaseOutcome::Unavailable(
                        "GitHub release response had no usable tag_name".into(),
                    ),
                },
                Err(e) => ReleaseOutcome::Unavailable(format!("GitHub sent unreadable JSON: {e}")),
            },
            Ok((404, _)) => ReleaseOutcome::NonePublished,
            Ok((403 | 429, _)) => ReleaseOutcome::RateLimited,
            Ok((other, _)) => ReleaseOutcome::Unavailable(format!("GitHub answered {other}")),
            Err(error) => ReleaseOutcome::Unavailable(error),
        }
    }
}

impl Default for GitHub {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(windows)]
fn curl_program() -> std::path::PathBuf {
    if let Some(root) = std::env::var_os("SystemRoot") {
        let candidate = std::path::PathBuf::from(root).join(r"System32\curl.exe");
        if candidate.is_file() {
            return candidate;
        }
    }
    std::path::PathBuf::from("curl.exe")
}

#[cfg(all(unix, not(target_os = "macos")))]
fn curl_program() -> std::path::PathBuf {
    let default = std::path::PathBuf::from("/usr/bin/curl");
    if default.is_file() {
        default
    } else {
        std::path::PathBuf::from("curl")
    }
}

/// One HTTP request through the system's curl: the status and the body.
/// `post` sends a JSON body.
async fn curl(url: &str, post: Option<String>) -> Result<(u16, String), String> {
    let url = url.to_string();
    tokio::task::spawn_blocking(move || {
        use std::io::Write;
        use std::process::{Command, Stdio};
        #[cfg(windows)]
        let mut command = {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let mut cmd = Command::new(curl_program());
            cmd.creation_flags(CREATE_NO_WINDOW);
            cmd
        };
        #[cfg(target_os = "macos")]
        let mut command = Command::new("/usr/bin/curl");
        #[cfg(all(unix, not(target_os = "macos")))]
        let mut command = Command::new(curl_program());
        command
            .args(["-sS", "--max-time"])
            .arg(TIMEOUT.as_secs().to_string())
            .args(["-H", "Accept: application/vnd.github+json"])
            .args(["-H", "X-GitHub-Api-Version: 2022-11-28"])
            .args(["-A", concat!("agent-screen/", env!("CARGO_PKG_VERSION"))])
            .args(["-w", "\n%{http_code}"]);
        if post.is_some() {
            command
                .args(["-X", "POST", "-H", "Content-Type: application/json"])
                // No 100-continue round trip for a body over 1 KB.
                .args(["-H", "Expect:"])
                .args(["--data-binary", "@-"]);
        }
        command
            .arg(&url)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().map_err(|e| format!("curl: {e}"))?;
        if let (Some(body), Some(mut stdin)) = (post, child.stdin.take()) {
            stdin
                .write_all(body.as_bytes())
                .map_err(|e| format!("curl: {e}"))?;
        }
        let out = child.wait_with_output().map_err(|e| format!("curl: {e}"))?;
        if !out.status.success() {
            let error = String::from_utf8_lossy(&out.stderr);
            return Err(format!(
                "no answer from {}: {}",
                host_of(&url),
                error.trim()
            ));
        }
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let (body, code) = text.rsplit_once('\n').unwrap_or(("", &text));
        let code = code
            .trim()
            .parse()
            .map_err(|_| "curl gave no status".to_string())?;
        Ok((code, body.to_string()))
    })
    .await
    .map_err(|e| e.to_string())?
}

fn host_of(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|parsed| {
            let host = parsed.host_str()?;
            Some(match parsed.port() {
                Some(port) => format!("{host}:{port}"),
                None => host.to_string(),
            })
        })
        .unwrap_or_else(|| url.to_string())
}

// MARK: Senders

/// A report on its way out: the redacted report and its prefilled form.
pub struct Outgoing {
    pub report: Report,
    pub url: String,
    pub agent: String,
    pub session_key: String,
}

/// What a sender did with a report.
#[derive(Debug, Clone, PartialEq)]
pub enum Sent {
    /// The user has turned agent bug reports off.
    Off,
    /// It waits on the menu bar's card for the user to open it.
    Waiting,
    /// The same failure was reported in the last day.
    Again { url: String },
    /// Five reports wait, or the relay filed three in the last hour.
    TooMany,
    /// A service filed the issue.
    Filed { number: u64, url: String },
}

type Sending<'a> = Pin<Box<dyn Future<Output = Result<Sent, ControlError>> + Send + 'a>>;

/// Where a report goes. Adapters: `Form`, and `Relay`, which is off.
pub trait Sender: Send + Sync {
    fn name(&self) -> &'static str;
    fn send<'a>(
        &'a self,
        control: &'a Control,
        out: &'a Outgoing,
        cancel: &'a CancellationToken,
    ) -> Sending<'a>;
}

/// Ask the app to take the report: `fileReport`. Its answer, and whether
/// the relay may file it now.
async fn file_report(
    control: &Control,
    out: &Outgoing,
    via: &str,
    cancel: &CancellationToken,
) -> Result<(Sent, bool), ControlError> {
    let reply = control
        .call_cancellable(
            ControlMethod::FileReport,
            &FileReportRequest {
                session_key: out.session_key.clone(),
                agent: out.agent.clone(),
                title: out.report.title.clone(),
                fingerprint: out.report.fingerprint.clone(),
                url: out.url.clone(),
                body: out.report.review(),
                via: via.to_string(),
            },
            cancel,
        )
        .await?;
    Ok(match reply.get("status").and_then(Value::as_str) {
        Some("send") => (Sent::Waiting, true),
        Some("off") => (Sent::Off, false),
        Some("again") => (
            Sent::Again {
                url: reply
                    .get("url")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .into(),
            },
            false,
        ),
        Some("too_many") => (Sent::TooMany, false),
        _ => (Sent::Waiting, false),
    })
}

/// The prefilled GitHub form. The report waits on the menu bar's card, and
/// the app opens the form only when the user clicks Open on GitHub there.
/// The user submits it under their own account.
pub struct Form;

impl Sender for Form {
    fn name(&self) -> &'static str {
        "github_form"
    }

    fn send<'a>(
        &'a self,
        control: &'a Control,
        out: &'a Outgoing,
        cancel: &'a CancellationToken,
    ) -> Sending<'a> {
        Box::pin(async move { Ok(file_report(control, out, "form", cancel).await?.0) })
    }
}

/// A service the owner may run that files the issue itself, so the user
/// needn't submit a form. None is deployed, so `RELAY` is unset and this
/// sender is never chosen. It posts only when the app says the user agreed
/// on a card that said reports go out without asking; otherwise the report
/// waits on the card like a form report (ADR 0024).
pub struct Relay {
    pub endpoint: Option<String>,
}

/// The relay's endpoint. None: no relay runs.
pub const RELAY: Option<&str> = None;

impl Sender for Relay {
    fn name(&self) -> &'static str {
        "relay"
    }

    fn send<'a>(
        &'a self,
        control: &'a Control,
        out: &'a Outgoing,
        cancel: &'a CancellationToken,
    ) -> Sending<'a> {
        Box::pin(async move {
            let Some(endpoint) = &self.endpoint else {
                return Err(ControlError::new(
                    "unsupported",
                    "the report relay is not enabled in this build",
                ));
            };
            let (sent, may_send) = file_report(control, out, "relay", cancel).await?;
            if !may_send {
                return Ok(sent);
            }
            let body = json!({
                "title": out.report.title,
                "body": out.report.body(),
                "fingerprint": out.report.fingerprint,
                "version": out.report.version,
            })
            .to_string();
            let (status, reply) = tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(ControlError::cancelled()),
                res = curl(endpoint, Some(body)) => res.map_err(|e| ControlError::new("unavailable", e))?,
            };
            let reply: Value = serde_json::from_str(&reply).unwrap_or_default();
            match (status, reply.get("number").and_then(Value::as_u64)) {
                (200 | 201, Some(number)) => Ok(Sent::Filed {
                    number,
                    url: reply
                        .get("url")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .into(),
                }),
                _ => Err(ControlError::new(
                    "failed",
                    format!("the report relay answered {status}"),
                )),
            }
        })
    }
}

/// The sender this build uses: the relay when one is configured, else the
/// form.
pub fn sender() -> Box<dyn Sender> {
    match RELAY {
        Some(endpoint) => Box::new(Relay {
            endpoint: Some(endpoint.into()),
        }),
        None => Box::new(Form),
    }
}

/// Whether reports may go through the relay: the card says so only then.
pub fn relay_on() -> bool {
    RELAY.is_some()
}

// MARK: The tool

/// The tool names quoted text in a report may keep: the redactor's
/// `words`, for the app's own reports too.
pub fn tool_names() -> Vec<String> {
    crate::tools::definitions()
        .iter()
        .filter_map(|t| t["name"].as_str().map(String::from))
        .collect()
}

/// The account name, which paths and logs can carry.
fn account() -> Option<String> {
    std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .ok()
        .filter(|name| !name.is_empty())
}

/// Run `report_issue`: redact, check for duplicates and fixes once the user
/// has agreed to reports, then send. `cancel` fires when the client cancels
/// the call.
#[expect(
    clippy::too_many_arguments,
    reason = "report_issue entrypoint wires the MCP tool dependencies explicitly"
)]
pub async fn run(
    args: &Object,
    session: &Session,
    control: &Control,
    client: ClientInfo,
    diagnostics: Value,
    github: &GitHub,
    sender: &dyn Sender,
    cancel: CancellationToken,
) -> Result<Value, ControlError> {
    let draft = crate::tools::decode::<crate::tools::ReportIssueParams>(args)?.into_draft()?;
    let context = control
        .call_cancellable(
            ControlMethod::ReportContext,
            &ReportContextRequest {
                session_key: session.key.clone(),
            },
            &cancel,
        )
        .await?;
    let Prepared {
        mut report,
        version,
        pipe,
        automatic,
        consent,
    } = prepare(&draft, &context, session, &client, diagnostics)?;
    let finish = |out: Value| finish(out, pipe.as_deref(), &version);

    if !automatic {
        return Ok(finish(outcome(
            "off",
            &report,
            None,
            "The user turned agent bug reports off in Agent Screen's menu. Nothing was sent. Show the user this report if they want to file it themselves.",
        )));
    }

    // The duplicate and fix checks read GitHub, but only once the user has
    // opened a report from the card: before that nothing leaves the Mac.
    // Without an answer the report goes on, saying the check couldn't run.
    let lookup = if consent {
        Some(look_up(github, &report.fingerprint, &cancel).await?)
    } else {
        None
    };
    let (found, latest, checked, release_unavailable) = match &lookup {
        Some(lookup) => (
            lookup.search.issues(),
            lookup.release.version(),
            lookup.duplicate_check_status(),
            lookup.release.is_unavailable(),
        ),
        None => (
            &[][..],
            None,
            "skipped: nothing is read from GitHub until the user has opened a report from the card once".to_string(),
            false,
        ),
    };
    match model::judge(&version, found, latest) {
        Verdict::Duplicate { found } => {
            return Ok(finish(with_issue(
                outcome(
                    "duplicate",
                    &report,
                    Some("checked"),
                    &format!(
                        "Issue #{} already tracks this failure. Nothing was filed. Tell the user it is known, with its link.",
                        found.number
                    ),
                ),
                &found,
            )));
        }
        Verdict::Fixed { found, latest } => {
            return Ok(finish(with_issue(
                outcome(
                    "fixed_in_newer_release",
                    &report,
                    Some(&checked),
                    &format!(
                        "Issue #{} was fixed and closed, and Agent Screen {latest} is out; the app on this Mac is {version}. Nothing was filed. Ask the user to update Agent Screen (menu bar icon, Check for Updates…), then try again.",
                        found.number
                    ),
                ),
                &found,
            )));
        }
        Verdict::File {
            regression_of: Some(number),
        } => {
            if let Some(more) = report.fields.iter_mut().find(|f| f.id == "more") {
                if release_unavailable {
                    write!(
                        more.text,
                        "\nThe same fingerprint is on issue #{number}, closed as fixed (latest release could not be checked)."
                    )
                    .ok();
                } else {
                    write!(
                        more.text,
                        "\nThe same fingerprint is on issue #{number}, closed as fixed: this may be a regression."
                    )
                    .ok();
                }
            }
        }
        Verdict::File { .. } => {}
    }

    let (url, shortened) = model::form_url(&report);
    let agent = crate::session::pretty_client_name(client.name.as_deref());
    let out = Outgoing {
        report,
        url,
        agent,
        session_key: session.key.clone(),
    };
    let sent = sender.send(control, &out, &cancel).await?;
    let (status, note) = sent_status(&sent);
    let mut result = outcome(status, &out.report, Some(&checked), &note);
    result["sender"] = json!(sender.name());
    result["form_shortened"] = json!(shortened);
    if let Sent::Filed { number, url } = &sent {
        result["issue"] = json!({ "number": number, "url": url });
    }
    Ok(finish(result))
}

struct Prepared {
    report: Report,
    /// The app's build, which is what the user updates.
    version: String,
    /// The client's MCP process version when it differs from the app's.
    pipe: Option<String>,
    /// Whether the user left agent bug reports on.
    automatic: bool,
    /// Whether the user has opened a report from the card, so GitHub may be read.
    consent: bool,
}

fn prepare(
    draft: &Draft,
    context: &Object,
    session: &Session,
    client: &ClientInfo,
    diagnostics: Value,
) -> Result<Prepared, ControlError> {
    let strings = |key: &str| -> Vec<String> {
        context
            .get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(String::from)
            .collect()
    };
    let text = |key: &str| context.get(key).and_then(Value::as_str).map(String::from);
    // The app's build, which is what the user updates. The process the
    // client started may be older: it keeps the binary it started from.
    let own = crate::diagnostics::build_identity(env!("CARGO_PKG_VERSION"));
    let version = text("version").unwrap_or(own.package_version);
    let pipe = diagnostics
        .pointer("/pipe/build/package_version")
        .and_then(Value::as_str)
        .filter(|pipe| *pipe != version)
        .map(String::from);
    let facts = Facts {
        version: version.clone(),
        revision: text("revision").or(own.git_revision),
        dirty: context.get("dirty").and_then(Value::as_bool).or(own.dirty),
        macos: text("macos"),
        client: client.name.clone(),
        client_version: client.version.clone(),
        aerospace: context.get("aerospace").and_then(Value::as_bool),
        diagnostics,
        log: strings("log"),
    };
    let mut redactor = Redactor::new(strings("titles"), tool_names()).with_private(
        strings("private")
            .into_iter()
            .chain([session.folder.clone()])
            .chain(account()),
    );
    if let Some(name) = text("name") {
        redactor = redactor.with_name(&name);
    }
    draft
        .validate_redacted(&redactor)
        .map_err(ControlError::invalid)?;
    Ok(Prepared {
        report: model::prepare(draft, &facts, &redactor),
        version,
        pipe,
        automatic: context
            .get("automatic")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        consent: context
            .get("consent")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
}

fn finish(mut out: Value, pipe: Option<&str>, version: &str) -> Value {
    if let Some(pipe) = pipe {
        let restart = format!(
            " This client runs AgentScreen mcp {pipe} and the app is {version}: ask the user to restart the client (not to update Agent Screen) so it uses the app's build."
        );
        out["note"] = json!(format!("{}{restart}", out["note"].as_str().unwrap_or("")));
        out["mcp_process_version"] = json!(pipe);
    }
    out
}

async fn look_up(
    github: &GitHub,
    fingerprint: &str,
    cancel: &CancellationToken,
) -> Result<LookupOutcome, ControlError> {
    let lookups = async { tokio::join!(github.search(fingerprint), github.latest_release()) };
    let (search, release) = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(ControlError::cancelled()),
        both = lookups => both,
    };
    Ok(LookupOutcome { search, release })
}

fn sent_status(sent: &Sent) -> (&'static str, String) {
    match sent {
        Sent::Off => (
            "off",
            "The user turned agent bug reports off. Nothing was sent.".to_string(),
        ),
        Sent::Waiting => (
            "waiting_for_user",
            "The report waits on the Bug Report Card under Agent Screen's menu bar icon. Nothing has left the Mac. The user reads it there, and Open on GitHub opens the prefilled form for them to review and submit. Tell the user. Don't call report_issue again for this failure.".to_string(),
        ),
        Sent::Again { url } => (
            "already_reported",
            format!("This failure was reported from this Mac in the last day ({url}). Nothing new was sent."),
        ),
        Sent::TooMany => (
            "too_many",
            "Five reports already wait on the card, or three went out in the last hour; this one was not sent. Show the user the report instead.".to_string(),
        ),
        Sent::Filed { number, url } => (
            "filed",
            format!("Filed as #{number}: {url}. Tell the user."),
        ),
    }
}

/// The tool's result: what happened, and the report exactly as it would
/// leave the Mac.
fn outcome(status: &str, report: &Report, checked: Option<&str>, note: &str) -> Value {
    let mut out = json!({
        "status": status,
        "note": note,
        "report": report.to_json(),
    });
    if let Some(checked) = checked {
        out["duplicate_check"] = json!(checked);
    }
    out
}

fn with_issue(mut out: Value, found: &Found) -> Value {
    out["issue"] = json!({
        "number": found.number,
        "url": found.url,
        "title": found.title,
        "state": match found.state {
            model::State::Open => "open",
            model::State::Closed => "closed",
        },
    });
    out
}

#[cfg(test)]
mod tests;
