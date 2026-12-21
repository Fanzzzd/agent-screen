use super::*;
use parking_lot::Mutex;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// A mock of GitHub's API: answers each request with the reply for the
/// first path prefix it starts with, and records the requests.
async fn mock(routes: Vec<(&'static str, u16, Value)>) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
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
            log.lock().push(request);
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

fn fake_app(context: Value, filed: &'static str) -> (Control, Arc<Mutex<Vec<Value>>>) {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let kept = requests.clone();
    let link = crate::control::AppLink::InProcess(Arc::new(move || {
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
                kept.lock().push(request.clone());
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
    (Control::new(link, Arc::default()), requests)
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

fn issue(number: u64, state: &str, reason: Option<&str>) -> Value {
    let mut item =
        json!({ "number": number, "state": state, "title": "t", "html_url": format!("u{number}") });
    if let Some(reason) = reason {
        item["state_reason"] = json!(reason);
    }
    item
}

fn filed(requests: &Mutex<Vec<Value>>) -> Option<Value> {
    requests
        .lock()
        .iter()
        .find(|r| r["method"] == "fileReport")
        .cloned()
}

async fn run_form(
    automatic: bool,
    consent: bool,
    diagnostics: Value,
    api: &str,
    cancel: CancellationToken,
) -> (Result<Value, ControlError>, Arc<Mutex<Vec<Value>>>) {
    let args = json!({
        "title": "left_click on Salaries 2026 - Numbers does nothing",
        "steps": ["Sam asked me to fill in the sheet on Someones-Mac.local"],
        "calls": [{ "tool": "computer", "arguments": { "action": "type", "display_id": 7, "text": "4321" } }],
        "expected": "the cell is selected",
        "actual": "nothing in acme-payroll changed during Payroll run",
        "tool": "computer",
        "error": "failed: window 12 did not respond"
    });
    let session = Session {
        key: "pipe:abc".into(),
        client: "Codex".into(),
        folder: "acme-payroll".into(),
    };
    let client = ClientInfo {
        name: Some("codex-mcp-client".into()),
        version: Some("0.50.0".into()),
    };
    let (control, requests) = fake_app(context(automatic, consent), "waiting");
    let out = run(
        args.as_object().unwrap(),
        &session,
        &control,
        client,
        diagnostics,
        &GitHub::at(api),
        &Form,
        cancel,
    )
    .await;
    (out, requests)
}

async fn run_mocked(
    automatic: bool,
    consent: bool,
    diagnostics: Value,
    routes: Vec<(&'static str, u16, Value)>,
) -> (Value, Arc<Mutex<Vec<String>>>, Arc<Mutex<Vec<Value>>>) {
    let (api, seen) = mock(routes).await;
    let (out, requests) = run_form(
        automatic,
        consent,
        diagnostics,
        &api,
        CancellationToken::new(),
    )
    .await;
    (out.unwrap(), seen, requests)
}

#[tokio::test]
async fn search_and_latest_release_read_the_mock() {
    let (api, seen) = mock(releases(
        "v0.1.50",
        json!([{ "number": 41, "state": "closed", "title": "click fails", "html_url": "https://github.com/Fanzzzd/agent-screen/issues/41" }]),
    ))
    .await;
    let github = GitHub::at(api);
    let SearchOutcome::Found(found) = github.search("agentscreen-0123456789ab").await else {
        panic!("expected SearchOutcome::Found");
    };
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].number, 41);
    assert_eq!(
        github.latest_release().await,
        ReleaseOutcome::Latest("0.1.50".into())
    );
    let requests = seen.lock().join("\n");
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
    assert_eq!(github.latest_release().await, ReleaseOutcome::NonePublished);
    assert_eq!(github.search("x").await, SearchOutcome::RateLimited);
    assert!(matches!(
        GitHub::at("http://127.0.0.1:9").search("x").await,
        SearchOutcome::Unavailable(_)
    ));
    // HTTP 404 on /search/issues is an endpoint error, never an empty issue list.
    let (not_found_api, _) = mock(vec![]).await;
    let not_found_gh = GitHub::at(not_found_api);
    assert_eq!(
        not_found_gh.latest_release().await,
        ReleaseOutcome::NonePublished
    );
    assert_eq!(
        not_found_gh.search("x").await,
        SearchOutcome::Unavailable("GitHub answered 404".into())
    );
}

#[tokio::test]
async fn malformed_http_200_release_is_unavailable_not_none_published() {
    for body in [
        json!({}),
        json!({ "tag_name": 42 }),
        json!({ "tag_name": "" }),
        json!({ "tag_name": "v" }),
    ] {
        let (api, _) = mock(vec![(
            "/repos/Fanzzzd/agent-screen/releases/latest",
            200,
            body.clone(),
        )])
        .await;
        let outcome = GitHub::at(api).latest_release().await;
        assert!(
            matches!(outcome, ReleaseOutcome::Unavailable(_)),
            "body {body} must be Unavailable, got {outcome:?}"
        );
    }

    // End-to-end: a closed fixed issue with a malformed HTTP 200 release payload
    // must report release unavailability instead of claiming a confirmed regression.
    let closed_fixed = json!({
        "number": 77,
        "state": "closed",
        "state_reason": "completed",
        "title": "click ignored",
        "html_url": "https://github.com/Fanzzzd/agent-screen/issues/77"
    });
    let (result, _, _) = run_mocked(
        true,
        true,
        json!({}),
        vec![
            ("/search/issues", 200, json!({ "items": [closed_fixed] })),
            (
                "/repos/Fanzzzd/agent-screen/releases/latest",
                200,
                json!({}),
            ),
        ],
    )
    .await;
    assert_eq!(result["status"], "waiting_for_user");
    let dup_check = result["duplicate_check"].as_str().unwrap();
    assert!(
        dup_check.starts_with("unavailable: release check failed:"),
        "{dup_check}"
    );
    let more = result["report"]["fields"]["more"].as_str().unwrap();
    assert!(
        more.contains("closed as fixed (latest release could not be checked)"),
        "{more}"
    );
    assert!(!more.contains("this may be a regression"), "{more}");
}

#[tokio::test]
async fn search_and_release_outcomes_stay_distinct_under_partial_failures() {
    // 1. Open duplicate found even when release lookup returns 500: duplicate_check is "checked".
    let (dup, _, requests) = run_mocked(
        true,
        true,
        json!({}),
        vec![
            (
                "/search/issues",
                200,
                json!({ "items": [issue(88, "open", None)] }),
            ),
            (
                "/repos/Fanzzzd/agent-screen/releases/latest",
                500,
                json!({ "message": "boom" }),
            ),
        ],
    )
    .await;
    assert_eq!(dup["status"], "duplicate");
    assert_eq!(dup["duplicate_check"], "checked");
    assert_eq!(dup["issue"]["number"], 88);
    assert!(filed(&requests).is_none());

    // 2. Closed-as-fixed issue found while release lookup is rate-limited:
    // does not falsely claim regression and names release check failure.
    let (unverified, _, requests) = run_mocked(
        true,
        true,
        json!({}),
        vec![
            (
                "/search/issues",
                200,
                json!({ "items": [issue(41, "closed", Some("completed"))] }),
            ),
            (
                "/repos/Fanzzzd/agent-screen/releases/latest",
                429,
                json!({ "message": "slow down" }),
            ),
        ],
    )
    .await;
    assert_eq!(unverified["status"], "waiting_for_user");
    let check = unverified["duplicate_check"].as_str().unwrap();
    assert!(
        check.contains("release check failed") && check.contains("rate limit"),
        "{check}"
    );
    let more = unverified["report"]["fields"]["more"].as_str().unwrap();
    assert!(
        more.contains("latest release could not be checked") && !more.contains("regression"),
        "{more}"
    );
    assert!(filed(&requests).is_some());

    // 3. Search fails with 503 while release lookup succeeds: still files with search error.
    let (search_err, _, requests) = run_mocked(
        true,
        true,
        json!({}),
        vec![
            ("/search/issues", 503, json!({})),
            (
                "/repos/Fanzzzd/agent-screen/releases/latest",
                200,
                json!({ "tag_name": "v0.1.99" }),
            ),
        ],
    )
    .await;
    assert_eq!(search_err["status"], "waiting_for_user");
    assert_eq!(
        search_err["duplicate_check"],
        "unavailable: GitHub answered 503"
    );
    assert!(filed(&requests).is_some());

    // 4. Both fail with different reasons: LookupOutcome reports both without dropping either.
    let both = LookupOutcome {
        search: SearchOutcome::RateLimited,
        release: ReleaseOutcome::Unavailable("GitHub answered 502".into()),
    };
    let summary = both.duplicate_check_status();
    assert!(
        summary.contains("search:")
            && summary.contains("rate limit")
            && summary.contains("release: GitHub answered 502"),
        "{summary}"
    );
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
    let draft = crate::tools::decode::<crate::tools::ReportIssueParams>(
        json!({ "title": "t", "expected": "e", "actual": "typed \"secret\"" })
            .as_object()
            .unwrap(),
    )
    .unwrap()
    .into_draft()
    .unwrap();
    let out = Outgoing {
        report: model::prepare(&draft, &Facts::default(), &Redactor::new([], [])),
        url: String::new(),
        agent: "Codex".into(),
        session_key: "k".into(),
    };
    let cancel = CancellationToken::new();
    let (control, _) = fake_app(context(true, true), "send");
    assert_eq!(
        Relay { endpoint: None }
            .send(&control, &out, &cancel)
            .await
            .unwrap_err()
            .code,
        "unsupported"
    );
    let relay = Relay {
        endpoint: Some(format!("{api}/report")),
    };
    // Without the consent the app keeps it on the card: no post.
    let (waiting, asked) = fake_app(context(true, true), "waiting");
    assert_eq!(
        relay.send(&waiting, &out, &cancel).await.unwrap(),
        Sent::Waiting
    );
    assert!(seen.lock().is_empty());
    assert_eq!(asked.lock()[0]["params"]["via"], "relay");
    assert_eq!(
        relay.send(&control, &out, &cancel).await.unwrap(),
        Sent::Filed {
            number: 300,
            url: "u300".into()
        }
    );
    // Pre-cancelled token short-circuits via `Control::call_cancellable`.
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    let (silent, silent_asked) = fake_app(context(true, true), "send");
    let err = Form.send(&silent, &out, &cancelled).await.unwrap_err();
    assert_eq!(err.code, "failed");
    assert!(err.message.contains("cancelled"), "{err}");
    assert!(silent_asked.lock().is_empty());
    let request = seen.lock().join("\n");
    assert!(request.starts_with("POST /report"));
    assert!(!request.contains("secret") && request.contains("[text]"));
}

#[tokio::test]
async fn before_consent_nothing_is_read_from_github_and_the_report_waits() {
    let (result, seen, requests) = run_mocked(
        true,
        false,
        json!({ "collector": "mcp" }),
        releases("v0.0.1", json!([])),
    )
    .await;
    assert_eq!(result["status"], "waiting_for_user");
    assert!(seen.lock().is_empty(), "GitHub was read");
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
    let field = |k| result["report"]["fields"][k].as_str().unwrap();
    assert!(field("agent").contains("codex-mcp-client 0.50.0"));
    assert!(field("diagnostics").starts_with("Agent Screen 0.1.41 (e3ac2970127c)"));
    assert!(field("logs").contains("placed display=7"));
    assert!(result.get("mcp_process_version").is_none());
}

#[tokio::test]
async fn after_consent_a_new_report_is_checked_and_still_waits() {
    let (result, seen, requests) =
        run_mocked(true, true, json!({}), releases("v0.0.1", json!([]))).await;
    assert_eq!(result["status"], "waiting_for_user");
    assert_eq!(result["duplicate_check"], "checked");
    assert_eq!(seen.lock().len(), 2);
    assert!(filed(&requests).is_some());
}

#[tokio::test]
async fn a_bug_fixed_in_a_newer_release_files_nothing() {
    let (result, _, requests) = run_mocked(
        true,
        true,
        json!({}),
        releases("v0.1.42", json!([issue(41, "closed", Some("completed"))])),
    )
    .await;
    assert_eq!(result["status"], "fixed_in_newer_release");
    assert_eq!(result["issue"]["number"], 41);
    let note = result["note"].as_str().unwrap();
    assert!(note.contains("update Agent Screen") && note.contains("is 0.1.41"));
    assert!(filed(&requests).is_none());
}

#[tokio::test]
async fn an_older_client_process_is_told_to_restart_not_update() {
    // The app runs the latest release; the client's process is older.
    let (result, _, requests) = run_mocked(
        true,
        true,
        json!({ "pipe": { "build": { "package_version": "0.1.39" } } }),
        releases("v0.1.41", json!([issue(41, "closed", Some("completed"))])),
    )
    .await;
    assert_eq!(result["status"], "waiting_for_user");
    assert_eq!(result["mcp_process_version"], "0.1.39");
    let note = result["note"].as_str().unwrap();
    assert!(
        note.contains("restart the client") && !note.contains("Check for Updates"),
        "{note}"
    );
    let more = result["report"]["fields"]["more"].as_str().unwrap();
    assert!(more.contains("issue #41, closed as fixed"), "{more}");
    assert!(filed(&requests).is_some());
}

#[tokio::test]
async fn an_open_duplicate_returns_its_number() {
    let (result, _, requests) = run_mocked(
        true,
        true,
        json!({}),
        releases("v0.0.1", json!([issue(52, "open", None)])),
    )
    .await;
    assert_eq!(result["status"], "duplicate");
    assert_eq!(result["issue"]["number"], 52);
    assert!(filed(&requests).is_none());
}

#[tokio::test]
async fn reporting_off_sends_nothing_and_reads_nothing() {
    let (result, seen, requests) = run_mocked(false, true, json!({}), vec![]).await;
    assert_eq!(result["status"], "off");
    assert!(seen.lock().is_empty());
    assert!(filed(&requests).is_none());
}

#[tokio::test]
async fn without_github_the_report_still_waits() {
    let (result, _) = run_form(
        true,
        true,
        json!({}),
        "http://127.0.0.1:9",
        CancellationToken::new(),
    )
    .await;
    let result = result.unwrap();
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
    let started = std::time::Instant::now();
    let cancel = CancellationToken::new();
    let trigger = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        trigger.cancel();
    });
    let (out, requests) = run_form(true, true, json!({}), &api, cancel).await;
    let error = out.unwrap_err();
    assert!(error.message.contains("cancelled"), "{error}");
    assert!(started.elapsed() < Duration::from_secs(3));
    assert!(filed(&requests).is_none());
}

#[tokio::test]
async fn redacted_report_json_matches_snapshot() {
    let (result, seen, _requests) = run_mocked(
        true,
        false,
        json!({ "displays": 1, "os": "macOS 26.1" }),
        vec![],
    )
    .await;
    pretty_assertions::assert_eq!(result["status"], "waiting_for_user");
    assert!(seen.lock().is_empty());
    let report = &result["report"];
    insta::with_settings!({ sort_maps => true }, {
        insta::assert_json_snapshot!(report, @r###"
        {
          "fields": {
            "actual": "nothing in [private] changed during [private]\n\nError from `computer`:\n\n```text\nfailed: window 12 did not respond\n```",
            "agent": "codex-mcp-client 0.50.0",
            "diagnostics": "Agent Screen 0.1.41 (e3ac2970127c)\n\n{\n  \"displays\": 1,\n  \"os\": \"macOS 26.1\"\n}",
            "expected": "the cell is selected",
            "logs": "2026-11-20 10:00:00.000 placed display=7 [window title] from [path]",
            "macos": "26.1",
            "more": "Filed by the agent with report_issue. Reproducible: unknown. AeroSpace: no.\nReport fingerprint: agentscreen-23d11a4d4d3e",
            "steps": "1. [private] asked me to fill in the sheet on [host]\n2. `computer` {\"action\":\"type\",\"display_id\":7,\"text\":\"[removed]\"}"
          },
          "fingerprint": "agentscreen-23d11a4d4d3e",
          "title": "left_click on [window title] does nothing",
          "version": "0.1.41"
        }
        "###);
    });
}

#[test]
fn report_issue_steps_accepts_inline_call_objects_while_keeping_string_schema() {
    let args = json!({
        "title": "click ignored",
        "steps": [
            "opened Calculator",
            { "tool": "computer", "arguments": { "action": "left_click", "display_id": 7 }, "result": "ok" }
        ],
        "expected": "button pressed",
        "actual": "nothing happened"
    });
    let parsed: crate::tools::ReportIssueParams =
        serde_json::from_value(args).expect("steps accepts both notes and call objects");
    let draft = parsed.into_draft().expect("valid draft");
    assert_eq!(draft.steps.len(), 2);
    assert!(matches!(
        draft.steps[0],
        agent_screen_model::report::Step::Note(_)
    ));
    assert!(matches!(
        draft.steps[1],
        agent_screen_model::report::Step::Call { ref tool, .. } if tool == "computer"
    ));
}

#[tokio::test]
async fn run_rejects_non_english_text_exposed_by_session_redactor() {
    let (api, seen) = mock(vec![]).await;
    let mut ctx = context(true, true);
    ctx["titles"] = json!(["Type \"foo"]);
    let (control, requests) = fake_app(ctx, "waiting");
    let session = Session {
        key: "pipe:abc".into(),
        client: "Codex".into(),
        folder: "acme-payroll".into(),
    };
    let client = ClientInfo {
        name: Some("codex-mcp-client".into()),
        version: Some("0.50.0".into()),
    };
    let expanded_actual = format!("Type \"Sam {}x中文\"", "x ".repeat(496));
    for (args, field) in [
        (
            json!({ "title": r#"Type "foo 中文""#, "expected": "e", "actual": "a" }),
            "title ",
        ),
        (
            json!({ "title": "t", "expected": "e", "actual": expanded_actual }),
            "actual ",
        ),
    ] {
        let err = run(
            args.as_object().unwrap(),
            &session,
            &control,
            client.clone(),
            json!({}),
            &GitHub::at(&api),
            &Form,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert_eq!(err.code, "invalid");
        assert!(err.message.starts_with(field), "{err}");
        assert!(!err.message.contains("中文") && !err.message.contains("Type \"foo"));
    }
    assert!(seen.lock().is_empty());
    assert!(filed(&requests).is_none());
}
