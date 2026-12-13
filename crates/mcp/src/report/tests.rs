use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// A mock of GitHub's API: answers each request with the reply for the
/// first path prefix it starts with, and records the requests.
async fn mock(
    routes: Vec<(&'static str, u16, Value)>,
) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = seen.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            // The head, then as much body as it announces.
            let mut bytes = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                let n = stream.read(&mut chunk).await.unwrap_or(0);
                bytes.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&bytes).into_owned();
                let done = text.split_once("\r\n\r\n").is_some_and(|(head, body)| {
                    let length = head
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                        })
                        .unwrap_or(0);
                    body.len() >= length
                });
                if n == 0 || done {
                    break;
                }
            }
            let request = String::from_utf8_lossy(&bytes).into_owned();
            let path = request
                .split_whitespace()
                .nth(1)
                .unwrap_or_default()
                .to_string();
            log.lock().unwrap().push(request);
            let (status, body) = routes
                .iter()
                .find(|(prefix, _, _)| path.starts_with(prefix))
                .map(|(_, s, b)| (*s, b.to_string()))
                .unwrap_or_else(|| (404, "{}".into()));
            let reply = format!(
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(reply.as_bytes()).await.ok();
        }
    });
    (format!("http://{address}"), seen)
}

#[tokio::test]
async fn search_and_latest_release_read_the_mock() {
    let (api, seen) = mock(vec![
        (
            "/search/issues",
            200,
            json!({ "items": [
                { "number": 41, "state": "closed", "title": "click fails", "html_url": "https://github.com/Fanzzzd/agent-screen/issues/41" }
            ]}),
        ),
        ("/repos/Fanzzzd/agent-screen/releases/latest", 200, json!({ "tag_name": "v0.1.50" })),
    ])
    .await;
    let github = GitHub::at(api);
    let found = github.search("agentscreen-0123456789ab").await.unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].number, 41);
    assert_eq!(
        github.latest_release().await.unwrap().as_deref(),
        Some("0.1.50")
    );
    let requests = seen.lock().unwrap().join("\n");
    assert!(
        requests.contains(
            "q=repo%3AFanzzzd%2Fagent-screen%20is%3Aissue%20%22agentscreen-0123456789ab%22"
        ),
        "{requests}"
    );
    // No token, and a generic client name.
    assert!(!requests.to_ascii_lowercase().contains("authorization"));
    assert!(
        requests.contains("user-agent: agent-screen/")
            || requests.contains("User-Agent: agent-screen/")
    );
}

#[tokio::test]
async fn no_release_and_a_rate_limit_are_told_apart() {
    let (api, _) = mock(vec![(
        "/search/issues",
        403,
        json!({ "message": "rate limit" }),
    )])
    .await;
    let github = GitHub::at(api);
    assert_eq!(github.latest_release().await.unwrap(), None);
    assert!(github.search("x").await.unwrap_err().contains("rate limit"));
    assert!(GitHub::at("http://127.0.0.1:9").search("x").await.is_err());
}

#[tokio::test]
async fn the_relay_posts_only_after_the_users_relay_consent() {
    assert!(RELAY.is_none() && !relay_on());
    assert_eq!(sender().name(), "github_form");
    let (api, seen) = mock(vec![(
        "/report",
        201,
        json!({ "number": 300, "url": "u300" }),
    )])
    .await;
    let draft = Draft::from_args(
        json!({ "title": "t", "expected": "e", "actual": "typed \"secret\"" })
            .as_object()
            .unwrap(),
    )
    .unwrap();
    let report = model::prepare(&draft, &Facts::default(), &Redactor::new([], []));
    let out = Outgoing {
        report,
        url: String::new(),
        agent: "Codex".into(),
        session_key: "k".into(),
    };
    let (control, _) = fake_app(context(true, true), "send");
    let off = Relay { endpoint: None }
        .send(&control, &out)
        .await
        .unwrap_err();
    assert_eq!(off.code, "unsupported");
    let relay = Relay {
        endpoint: Some(format!("{api}/report")),
    };
    // Without the consent the app keeps it on the card: no post.
    let (waiting, asked) = fake_app(context(true, true), "waiting");
    assert_eq!(relay.send(&waiting, &out).await.unwrap(), Sent::Waiting);
    assert!(seen.lock().unwrap().is_empty());
    assert_eq!(asked.lock().unwrap()[0]["params"]["via"], "relay");
    assert_eq!(
        relay.send(&control, &out).await.unwrap(),
        Sent::Filed {
            number: 300,
            url: "u300".into()
        }
    );
    let request = seen.lock().unwrap().join("\n");
    assert!(request.starts_with("POST /report"));
    assert!(!request.contains("secret") && request.contains("[text]"));
}

fn fake_app(
    context: Value,
    filed: &'static str,
) -> (Control, std::sync::Arc<std::sync::Mutex<Vec<Value>>>) {
    use tokio::io::AsyncBufReadExt;
    let requests = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let kept = requests.clone();
    let link = crate::control::AppLink::InProcess(std::sync::Arc::new(move || {
        let (host_writes, app_reads) = tokio::io::duplex(1 << 16);
        let (mut app_writes, host_reads) = tokio::io::duplex(1 << 16);
        let (kept, context) = (kept.clone(), context.clone());
        tokio::spawn(async move {
            let mut lines = tokio::io::BufReader::new(app_reads).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let request: Value = serde_json::from_str(&line).unwrap();
                let result = match request["method"].as_str().unwrap() {
                    "reportContext" => context.clone(),
                    "fileReport" => json!({ "status": filed }),
                    _ => json!({}),
                };
                kept.lock().unwrap().push(request.clone());
                let reply = json!({ "id": request["id"], "result": result });
                app_writes
                    .write_all(format!("{reply}\n").as_bytes())
                    .await
                    .unwrap();
            }
        });
        (
            Box::new(host_reads) as crate::endpoint::Reader,
            Box::new(host_writes) as crate::endpoint::Writer,
        )
    }));
    (Control::new(link, std::sync::Arc::default()), requests)
}

fn session() -> Session {
    Session {
        key: "pipe:abc".into(),
        client: "Codex".into(),
        folder: "acme-payroll".into(),
    }
}

fn context(automatic: bool, consent: bool) -> Value {
    json!({
        "version": "0.1.41",
        "revision": "e3ac2970127c5bbbaddc99923465df14d3f13e51",
        "dirty": false,
        "macos": "26.1",
        "automatic": automatic,
        "consent": consent,
        "aerospace": false,
        "titles": ["Salaries 2026 - Numbers"],
        "private": ["Payroll run", "Someones-Mac.local"],
        "name": "Sam Someone",
        "log": ["2026-11-20 10:00:00.000 placed display=7 \"Salaries 2026 - Numbers\" from /Users/someone/acme-payroll/s.numbers"]
    })
}

fn args() -> Object {
    json!({
        "title": "left_click on Salaries 2026 - Numbers does nothing",
        "steps": ["Sam asked me to fill in the sheet on Someones-Mac.local"],
        "calls": [{ "tool": "computer", "arguments": { "display_id": 7, "action": "type", "text": "4321" } }],
        "expected": "the cell is selected",
        "actual": "nothing in acme-payroll changed during Payroll run",
        "tool": "computer",
        "error": "failed: window 12 did not respond"
    })
    .as_object()
    .unwrap()
    .clone()
}

fn client() -> ClientInfo {
    ClientInfo {
        name: Some("codex-mcp-client".into()),
        version: Some("0.50.0".into()),
    }
}

fn never() -> crate::tools::Cancelled {
    Box::pin(std::future::pending())
}

fn releases(tag: &str, items: Value) -> Vec<(&'static str, u16, Value)> {
    let mut found = json!({});
    found["items"] = items;
    vec![
        ("/search/issues", 200, found),
        (
            "/repos/Fanzzzd/agent-screen/releases/latest",
            200,
            json!({ "tag_name": tag }),
        ),
    ]
}

fn filed(requests: &std::sync::Mutex<Vec<Value>>) -> Option<Value> {
    requests
        .lock()
        .unwrap()
        .iter()
        .find(|r| r["method"] == "fileReport")
        .cloned()
}

#[tokio::test]
async fn before_consent_nothing_is_read_from_github_and_the_report_waits() {
    let (api, seen) = mock(releases("v0.0.1", json!([]))).await;
    let (control, requests) = fake_app(context(true, false), "waiting");
    let result = run(
        &args(),
        &session(),
        &control,
        client(),
        json!({ "collector": "mcp" }),
        &GitHub::at(api),
        &Form,
        never(),
    )
    .await
    .unwrap();
    assert_eq!(result["status"], "waiting_for_user");
    assert!(seen.lock().unwrap().is_empty(), "GitHub was read");
    assert!(
        result["duplicate_check"]
            .as_str()
            .unwrap()
            .starts_with("skipped")
    );
    let filed = filed(&requests).expect("the report reached the app");
    assert_eq!(filed["params"]["sessionKey"], "pipe:abc");
    assert_eq!(filed["params"]["agent"], "Codex");
    assert_eq!(filed["params"]["via"], "form");
    let url = filed["params"]["url"].as_str().unwrap();
    let body = filed["params"]["body"].as_str().unwrap();
    assert!(body.starts_with("### Title"), "{body}");
    let shown = result["report"].to_string();
    for sent in [url, body, shown.as_str()] {
        for gone in [
            "Salaries",
            "4321",
            "acme-payroll",
            "someone",
            "Someones-Mac",
            "Sam",
            "s.numbers",
            "Payroll run",
        ] {
            assert!(!sent.contains(gone), "{gone} in {sent}");
        }
    }
    assert!(url.contains("&macos=26.1"));
    let fields = &result["report"]["fields"];
    assert!(
        fields["agent"]
            .as_str()
            .unwrap()
            .contains("codex-mcp-client 0.50.0")
    );
    assert!(
        fields["diagnostics"]
            .as_str()
            .unwrap()
            .starts_with("Agent Screen 0.1.41 (e3ac2970127c)")
    );
    assert!(
        fields["logs"]
            .as_str()
            .unwrap()
            .contains("placed display=7")
    );
    assert!(result.get("mcp_process_version").is_none());
}

#[tokio::test]
async fn after_consent_a_new_report_is_checked_and_still_waits() {
    let (api, seen) = mock(releases("v0.0.1", json!([]))).await;
    let (control, requests) = fake_app(context(true, true), "waiting");
    let result = run(
        &args(),
        &session(),
        &control,
        client(),
        json!({}),
        &GitHub::at(api),
        &Form,
        never(),
    )
    .await
    .unwrap();
    assert_eq!(result["status"], "waiting_for_user");
    assert_eq!(result["duplicate_check"], "checked");
    assert_eq!(seen.lock().unwrap().len(), 2);
    assert!(filed(&requests).is_some());
}

#[tokio::test]
async fn a_bug_fixed_in_a_newer_release_files_nothing() {
    let (api, _) = mock(releases(
        "v0.1.42",
        json!([{ "number": 41, "state": "closed", "state_reason": "completed", "title": "t", "html_url": "u41" }]),
    ))
    .await;
    let (control, requests) = fake_app(context(true, true), "waiting");
    let result = run(
        &args(),
        &session(),
        &control,
        client(),
        json!({}),
        &GitHub::at(api),
        &Form,
        never(),
    )
    .await
    .unwrap();
    assert_eq!(result["status"], "fixed_in_newer_release");
    assert_eq!(result["issue"]["number"], 41);
    let note = result["note"].as_str().unwrap();
    assert!(note.contains("update Agent Screen") && note.contains("is 0.1.41"));
    assert!(filed(&requests).is_none());
}

#[tokio::test]
async fn an_older_client_process_is_told_to_restart_not_update() {
    // The app runs the latest release; the client's process is older.
    let (api, _) = mock(releases(
        "v0.1.41",
        json!([{ "number": 41, "state": "closed", "state_reason": "completed", "title": "t", "html_url": "u41" }]),
    ))
    .await;
    let (control, requests) = fake_app(context(true, true), "waiting");
    let result = run(
        &args(),
        &session(),
        &control,
        client(),
        json!({ "pipe": { "build": { "package_version": "0.1.39" } } }),
        &GitHub::at(api),
        &Form,
        never(),
    )
    .await
    .unwrap();
    assert_eq!(result["status"], "waiting_for_user");
    assert_eq!(result["mcp_process_version"], "0.1.39");
    let note = result["note"].as_str().unwrap();
    assert!(note.contains("restart the client"), "{note}");
    assert!(!note.contains("Check for Updates"), "{note}");
    let more = result["report"]["fields"]["more"].as_str().unwrap();
    assert!(more.contains("issue #41, closed as fixed"), "{more}");
    assert!(filed(&requests).is_some());
}

#[tokio::test]
async fn an_open_duplicate_returns_its_number() {
    let (api, _) = mock(releases(
        "v0.0.1",
        json!([{ "number": 52, "state": "open", "title": "t", "html_url": "u52" }]),
    ))
    .await;
    let (control, requests) = fake_app(context(true, true), "waiting");
    let result = run(
        &args(),
        &session(),
        &control,
        client(),
        json!({}),
        &GitHub::at(api),
        &Form,
        never(),
    )
    .await
    .unwrap();
    assert_eq!(result["status"], "duplicate");
    assert_eq!(result["issue"]["number"], 52);
    assert!(filed(&requests).is_none());
}

#[tokio::test]
async fn reporting_off_sends_nothing_and_reads_nothing() {
    let (api, seen) = mock(vec![]).await;
    let (control, requests) = fake_app(context(false, true), "waiting");
    let result = run(
        &args(),
        &session(),
        &control,
        client(),
        json!({}),
        &GitHub::at(api),
        &Form,
        never(),
    )
    .await
    .unwrap();
    assert_eq!(result["status"], "off");
    assert!(seen.lock().unwrap().is_empty());
    assert!(filed(&requests).is_none());
}

#[tokio::test]
async fn without_github_the_report_still_waits() {
    let (control, _) = fake_app(context(true, true), "waiting");
    let result = run(
        &args(),
        &session(),
        &control,
        client(),
        json!({}),
        &GitHub::at("http://127.0.0.1:9"),
        &Form,
        never(),
    )
    .await
    .unwrap();
    assert_eq!(result["status"], "waiting_for_user");
    assert!(
        result["duplicate_check"]
            .as_str()
            .unwrap()
            .starts_with("unavailable")
    );
}

#[tokio::test]
async fn a_cancelled_call_stops_waiting_for_github() {
    // A server that takes the connection and never answers.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            held.push(stream);
        }
        drop(held);
    });
    let (control, requests) = fake_app(context(true, true), "waiting");
    let started = std::time::Instant::now();
    let error = run(
        &args(),
        &session(),
        &control,
        client(),
        json!({}),
        &GitHub::at(api),
        &Form,
        Box::pin(tokio::time::sleep(Duration::from_millis(200))),
    )
    .await
    .unwrap_err();
    assert!(error.message.contains("cancelled"), "{error}");
    assert!(started.elapsed() < Duration::from_secs(3));
    assert!(filed(&requests).is_none());
}
