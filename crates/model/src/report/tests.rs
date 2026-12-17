use super::filing::HOUR_MS;
use super::*;

fn redactor() -> Redactor {
    Redactor::new(
        [
            "Q3 Budget · Numbers".to_string(),
            "Inbox (1,204) - Mail".to_string(),
        ],
        ["computer".to_string(), "create_display".to_string()],
    )
}

fn simple_draft(title: &str, expected: &str, actual: &str) -> Draft {
    Draft {
        title: title.into(),
        steps: Vec::new(),
        expected: expected.into(),
        actual: actual.into(),
        reproducible: Reproducible::Unknown,
        tool: None,
        error: None,
    }
    .validate()
    .unwrap()
}

fn facts() -> Facts {
    Facts {
        version: "0.1.41".into(),
        revision: Some("e3ac2970127c5bbbaddc99923465df14d3f13e51".into()),
        dirty: Some(false),
        macos: Some("26.1".into()),
        client: Some("codex-mcp-client".into()),
        client_version: Some("0.50.0".into()),
        aerospace: Some(false),
        diagnostics: json!({ "report_schema_version": 1, "collector": "mcp" }),
        log: vec![
            "2026-11-20 10:00:01.000 created display=5 unit=3 at=0,0 size=1280x800 ".into(),
            "2026-11-20 10:00:02.000 placed display=5 window \"Q3 Budget · Numbers\" from /Users/alice/Documents/q3.numbers".into(),
        ],
    }
}

#[test]
fn redaction_drops_window_titles_typed_text_links_and_paths() {
    let r = redactor();
    let out = r.text(
        "Clicked Q3 Budget · Numbers, typed \"my secret password\" and 'hello there', opened https://bank.example.com/login?u=alice, \
         saved to /Users/alice/Documents/taxes.pdf and ~/Desktop/notes.txt, mailed alice@example.com, saw docs.example.com/page.",
    );
    for gone in [
        "Q3 Budget",
        "secret password",
        "hello there",
        "bank.example.com",
        "alice",
        "taxes.pdf",
        "notes.txt",
        "docs.example.com",
    ] {
        assert!(!out.contains(gone), "{gone} in {out}");
    }
    for marker in [TITLE, TEXT, LINK, PATH, EMAIL] {
        assert!(out.contains(marker), "{marker} missing in {out}");
    }
    // Agent Screen's own words, numbers and plain English stay.
    let kept = r.text("computer returned \"not_found\" for display 5; it didn't click at 10, 20.");
    assert_eq!(
        kept,
        "computer returned \"not_found\" for display 5; it didn't click at 10, 20."
    );
}

#[test]
fn a_known_name_inside_a_path_goes_with_the_path() {
    let r = redactor().with_private(["acme-payroll".to_string()]);
    assert_eq!(
        r.text("saved /Users/x/acme-payroll/s.numbers in acme-payroll"),
        format!("saved {PATH} in {PRIVATE}")
    );
}

/// Each leak the review of #240 found, unquoted.
#[test]
fn redaction_drops_keys_of_any_length() {
    let r = redactor();
    for (secret, kept) in [
        ("ghp_abc123", ""),
        ("gho_16C7e42F292c6912E7710c838347Ae178B4a", ""),
        ("github_pat_11ABCDEFG0_xyz", ""),
        ("sk-proj-abc", ""),
        ("sk-ant-api03-short", ""),
        ("xoxb-1-2", ""),
        ("AKIAIOSFODNN7EXAMPLE", ""),
        ("eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.sig", ""),
        ("Bearer abc.def", "Bearer"),
        ("Authorization: Bearer abc", "Authorization:"),
        ("password=hunter2", "password="),
        ("api_key: q1w2e3", "api_key:"),
        ("token=abc", "token="),
    ] {
        let out = r.text(&format!("it failed with {secret} here"));
        let gone = secret.rsplit([' ', '=']).next().unwrap();
        assert!(!out.contains(gone), "{secret}: {out}");
        assert!(out.contains(SECRET), "{secret}: {out}");
        assert!(
            out.contains(kept) && out.ends_with(" here"),
            "{secret}: {out}"
        );
    }
}

#[test]
fn redaction_drops_hosts_addresses_and_file_names() {
    let r = redactor().with_private([
        "Alices-MacBook-Pro".to_string(),
        "Alice's MacBook Pro".to_string(),
    ]);
    for (text, gone, marker) in [
        ("open acme.internal now", "acme", HOST),
        ("open bank.ca now", "bank", HOST),
        ("open x.com.au now", "x.com", HOST),
        ("open Printer.local now", "Printer", HOST),
        ("open localhost:3000 now", "localhost", HOST),
        ("open localhost now", "localhost", HOST),
        ("open 192.168.1.5 now", "192.168", HOST),
        ("open 10.0.0.2:8080 now", "10.0", HOST),
        ("open fe80::1ff:fe23:4567:890a now", "fe80", HOST),
        ("open Documents/taxes/2025.pdf now", "taxes", PATH),
        ("open Documents/taxes now", "taxes", PATH),
        ("open src\\main.rs now", "main", PATH),
        ("open Q3-salaries.xlsx now", "salaries", FILE),
        ("open main.c now", "main", FILE),
        ("open Alices-MacBook-Pro.local now", "Alices", HOST),
        ("on Alices-MacBook-Pro now", "Alices", PRIVATE),
        ("on Alice's MacBook Pro now", "MacBook", PRIVATE),
        ("mail bob.smith+x@corp.example now", "bob", EMAIL),
    ] {
        let out = r.text(text);
        assert!(!out.contains(gone), "{text}: {out}");
        assert!(out.contains(marker), "{text}: {out}");
        assert!(
            out.starts_with(&text[..3]) && out.ends_with(" now"),
            "{text}: {out}"
        );
    }
    // Versions, times, fractions, ratios and plain English stay.
    let kept = "Agent Screen 0.1.41 at 12:30:45 took 1/2 of it, e.g. a 16:9 window and/or more.";
    assert_eq!(r.text(kept), kept);
}

/// Chinese prose has no spaces between words; the review of #240 found
/// each of these passing through.
#[test]
fn redaction_works_in_chinese_prose() {
    let r = redactor().with_name("张伟");
    for (text, gone, marker) in [
        ("打开了report.pdf", "report", FILE),
        ("文件 report.pdf。", "report", FILE),
        ("连接git.acme.internal失败", "acme", HOST),
        ("ip是192.168.1.5", "192.168", HOST),
        (
            "密钥ghp_16C7e42F292c6912E7710c838347Ae178B4a",
            "ghp_",
            SECRET,
        ),
        ("（sk-ant-api03-abc）已失效", "sk-ant", SECRET),
        (
            "令牌：eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.sig，过期了",
            "eyJ",
            SECRET,
        ),
        ("密码是hunter2，不对", "hunter2", SECRET),
        ("password：hunter2", "hunter2", SECRET),
        ("保存到/Users/zw/文档/税务/2025.pdf了", "税务", PATH),
        ("发邮件给zw@corp.example吧", "zw@", EMAIL),
        ("我和张伟一起测试", "张伟", PRIVATE),
        ("张伟说点击无效", "张伟", PRIVATE),
    ] {
        let out = r.text(text);
        assert!(!out.contains(gone), "{text}: {out}");
        assert!(out.contains(marker), "{text}: {out}");
    }
    // The Chinese around a match stays, and so do Agent Screen's words.
    assert_eq!(r.text("打开了report.pdf"), format!("打开了{FILE}"));
    assert_eq!(r.text("文件 report.pdf。"), format!("文件 {FILE}。"));
    assert_eq!(
        r.text("连接git.acme.internal失败"),
        format!("连接{HOST}失败")
    );
    let kept = "computer 的 left_click 在 display 5 上没有反应，版本 0.1.41。";
    assert_eq!(r.text(kept), kept);
    // One character of a name, or a name inside a longer Latin word, stays.
    assert_eq!(r.text("张先生"), "张先生");
    let latin = redactor().with_name("Alice Smith");
    assert_eq!(
        latin.text("Alice说点击无效"),
        format!("{PRIVATE}说点击无效")
    );
}

#[test]
fn a_key_counts_wherever_it_starts() {
    let r = redactor();
    for text in [
        "key:ghp_abc123",
        "(github_pat_11ABC)",
        "auth=sk-proj-x",
        "x/AKIAIOSFODNN7EXAMPLE",
    ] {
        let out = r.text(text);
        assert!(out.contains(SECRET), "{text}: {out}");
    }
    // A word that merely contains a prefix stays.
    assert_eq!(r.text("task-runner risk-free"), "task-runner risk-free");
}

#[test]
fn redaction_drops_the_users_name_and_home() {
    let r = redactor()
        .with_name("Alice Q. Smith")
        .with_private(["/Users/alice".to_string()]);
    let out = r.text("alice's file was in /Users/alice; Alice Q. Smith and SMITH saw it");
    for gone in ["alice", "Alice", "Smith", "SMITH", "/Users"] {
        assert!(!out.contains(gone), "{gone} in {out}");
    }
    assert!(out.contains(PRIVATE) && out.contains(PATH), "{out}");
    // A short word of the name, and words that only contain it, stay.
    assert_eq!(r.text("Q. smithing"), "Q. smithing");
}

#[test]
fn redaction_drops_screenshots_and_other_quotes() {
    let r = redactor();
    let shot = format!("data:image/png;base64,{}", "A".repeat(200));
    let out = r.text(&format!(
        "the screenshot was {shot} and {}",
        "QUJD".repeat(40)
    ));
    assert!(!out.contains("AAAA") && !out.contains("QUJD"), "{out}");
    assert_eq!(out.matches(DATA).count(), 2);
    let out = r.text("the window said “Payment failed” and 「付款失败」 and `rm -rf`");
    assert!(!out.contains("Payment") && !out.contains("付款") && !out.contains("rm -rf"));
}

#[test]
fn arguments_keep_handles_and_drop_the_users_words() {
    let r = redactor();
    let args = json!({
        "display_id": 5, "action": "type", "text": "dear Bob, my PIN is 4321",
        "coordinate": [10, 20], "title": "Taxes 2026", "url": "https://example.com",
        "match": { "role": "button", "text": "Pay now" }, "user_instruction": "move my Slack"
    });
    let out = Value::Object(r.arguments(args.as_object().unwrap())).to_string();
    for gone in ["Bob", "4321", "Taxes", "example.com", "Pay now", "Slack"] {
        assert!(!out.contains(gone), "{gone} in {out}");
    }
    assert!(out.contains("\"display_id\":5") && out.contains("[10,20]"));
    assert!(out.contains("\"action\":\"type\"") && out.contains("\"role\":\"button\""));
}

#[test]
fn a_report_carries_the_versions_and_no_user_data() {
    let d = Draft {
        title: "computer left_click on Q3 Budget · Numbers did nothing".into(),
        steps: vec![
            Step::Note("Opened /Users/alice/Documents/q3.numbers".into()),
            Step::Call {
                tool: "computer".into(),
                arguments: json!({ "display_id": 5, "action": "type", "text": "hunter2" })
                    .as_object()
                    .unwrap()
                    .clone(),
                result: Some("typed into \"Inbox (1,204) - Mail\"".into()),
            },
            Step::Call {
                tool: "some_other_server_tool".into(),
                arguments: Map::new(),
                result: None,
            },
        ],
        expected: "The cell at https://intranet.corp.com/x is selected".into(),
        actual: "Nothing happened".into(),
        reproducible: Reproducible::Always,
        tool: Some("computer".into()),
        error: Some("window 4021 is not on display 5".into()),
    }
    .validate()
    .unwrap();
    let report = prepare(&d, &facts(), &redactor());
    let all = format!("{} {}", report.title, report.body());
    for gone in [
        "Q3 Budget",
        "alice",
        "q3.numbers",
        "hunter2",
        "Inbox",
        "intranet",
        "some_other_server_tool",
    ] {
        assert!(!all.contains(gone), "{gone} in {all}");
    }
    assert!(
        report
            .field("diagnostics")
            .unwrap()
            .starts_with("Agent Screen 0.1.41 (e3ac2970127c)")
    );
    assert_eq!(report.field("macos"), Some("26.1"));
    assert_eq!(report.field("agent"), Some("codex-mcp-client 0.50.0"));
    assert!(report.field("logs").unwrap().contains("created display=5"));
    assert!(report.field("more").unwrap().contains(&report.fingerprint));
    let review = report.review();
    assert!(review.starts_with(&format!(
        "### Title\n\n{}\n\n### Steps to reproduce",
        report.title
    )));
    assert!(review.find("### Actual") < review.find("### App and MCP diagnostics"));
    assert_eq!(
        review.len(),
        report.body().len() + format!("### Title\n\n{}\n\n", report.title).len()
    );
    assert!(
        report
            .field("actual")
            .unwrap()
            .contains("window 4021 is not on display 5")
    );
}

#[test]
fn the_fingerprint_ignores_numbers_and_wording() {
    let a = fingerprint(
        Some("computer"),
        Some("window 4021 is not on display 5"),
        "a",
    );
    let b = fingerprint(
        Some("computer"),
        Some("window 77 is not on  display 12"),
        "b",
    );
    let c = fingerprint(
        Some("launch_app"),
        Some("window 77 is not on display 12"),
        "b",
    );
    assert_eq!(a, b);
    assert_ne!(a, c);
    assert!(a.starts_with("agentscreen-") && a.len() == "agentscreen-".len() + 12);
}

#[test]
fn the_form_url_fits_githubs_limit() {
    let mut d = simple_draft("t", "e", &"it failed ".repeat(500));
    d.steps = (0..30)
        .map(|i| Step::Note(format!("step {i} {}", "then clicked ".repeat(20))))
        .collect();
    let mut f = facts();
    f.log = (0..30)
        .map(|i| format!("line {i} display=5 {}", "kept ".repeat(50)))
        .collect();
    let report = prepare(&d, &f, &redactor());
    let (url, cut) = form_url(&report);
    assert!(cut && url.len() <= MAX_URL, "{}", url.len());
    assert!(url.starts_with(
        "https://github.com/Fanzzzd/agent-screen/issues/new?template=bug_report.yml&title=t"
    ));
    let short = prepare(&simple_draft("a b", "e", "x"), &facts(), &redactor());
    let (url, cut) = form_url(&short);
    assert!(!cut && url.contains("title=a%20b") && url.contains("&macos=26.1"));
}

fn found(number: u64, state: State) -> Found {
    Found {
        number,
        state,
        reason: (state == State::Closed).then(|| "completed".into()),
        title: "t".into(),
        url: format!("https://github.com/{REPO}/issues/{number}"),
    }
}

#[test]
fn an_open_match_is_a_duplicate_and_a_closed_one_asks_to_update() {
    assert_eq!(
        judge("0.1.41", &[], Some("0.1.42")),
        Verdict::File {
            regression_of: None
        }
    );
    assert!(matches!(
        judge("0.1.41", &[found(9, State::Closed), found(12, State::Open)], Some("0.1.42")),
        Verdict::Duplicate { found } if found.number == 12
    ));
    assert_eq!(
        judge("0.1.41", &[found(9, State::Closed)], Some("v0.1.42")),
        Verdict::Fixed {
            found: found(9, State::Closed),
            latest: "0.1.42".into()
        }
    );
    assert_eq!(
        judge("0.1.42", &[found(9, State::Closed)], Some("v0.1.42")),
        Verdict::File {
            regression_of: Some(9)
        }
    );
    assert_eq!(
        judge("0.1.41", &[found(9, State::Closed)], None),
        Verdict::File {
            regression_of: Some(9)
        }
    );
}

#[test]
fn only_an_issue_closed_as_fixed_counts() {
    for reason in [Some("not_planned"), Some("duplicate"), None] {
        let closed = Found {
            reason: reason.map(String::from),
            ..found(9, State::Closed)
        };
        assert_eq!(
            judge("0.1.41", &[closed], Some("0.1.42")),
            Verdict::File {
                regression_of: None
            },
            "{reason:?}"
        );
    }
}

#[test]
fn versions_compare_by_number() {
    assert!(older("0.1.9", "0.1.10"));
    assert!(older("v0.1.41", "0.2.0"));
    assert!(!older("0.1.41", "0.1.41"));
    assert!(!older("0.2.0", "0.1.99"));
    assert!(!older("dev", "0.1.0"));
}

#[test]
fn search_replies_skip_pull_requests() {
    let reply = json!({ "items": [
        { "number": 3, "state": "open", "title": "a", "html_url": "u3" },
        { "number": 4, "state": "closed", "title": "b", "html_url": "u4", "pull_request": {} },
        { "number": 5, "state": "closed", "title": "c", "html_url": "u5" }
    ]});
    let found = parse_search(&reply);
    assert_eq!(found.iter().map(|f| f.number).collect::<Vec<_>>(), [3, 5]);
    assert_eq!(found[1].state, State::Closed);
    assert_eq!(
        search_query("agentscreen-abc"),
        "repo:Fanzzzd/agent-screen is:issue \"agentscreen-abc\""
    );
}

fn filing(n: u32) -> Filing {
    Filing {
        agent: "Codex".into(),
        title: format!("t{n}"),
        fingerprint: format!("agentscreen-{n}"),
        url: format!("u{n}"),
        body: format!("body {n}"),
    }
}

#[test]
fn every_form_report_waits_and_one_click_opens_one() {
    let mut reports = Reports::default();
    let Filed::Waiting(first) = reports.file(filing(1), Via::Form, 1) else {
        panic!("a report should wait");
    };
    let Filed::Waiting(second) = reports.file(filing(2), Via::Form, 2) else {
        panic!("a report should wait");
    };
    // The same failure again replaces the one waiting.
    assert_eq!(
        reports.file(filing(2), Via::Form, 2),
        Filed::Waiting(second)
    );
    assert_eq!(reports.pending_count(), 2);
    assert_eq!(reports.open(first, false, 3), Some("u1".into()));
    assert!(reports.consent && !reports.relay_consent);
    assert_eq!(reports.pending().unwrap().id, second);
    // After the consent a form report still waits for a click.
    assert!(matches!(
        reports.file(filing(3), Via::Form, 4),
        Filed::Waiting(_)
    ));
    assert_eq!(reports.open(second, false, 5), Some("u2".into()));
    assert_eq!(reports.open(second, false, 5), None);
    assert_eq!(reports.reported().next().unwrap().title, "t2");
    reports.set_automatic(false);
    assert!(reports.pending().is_none());
    assert_eq!(reports.file(filing(4), Via::Form, 6), Filed::Off);
    let saved = Reports::from_json(&reports.to_json());
    assert!(!saved.automatic && saved.consent && !saved.relay_consent);
    assert_eq!(saved.reported().count(), 2);
    assert_eq!(
        saved.reported().next().unwrap().fingerprint,
        "agentscreen-2"
    );
}

#[test]
fn the_relay_files_only_after_a_card_that_said_so() {
    let mut reports = Reports::default();
    // Before any consent, and after a form-only consent, it waits.
    let Filed::Waiting(id) = reports.file(filing(1), Via::Relay, 0) else {
        panic!("the relay needs consent");
    };
    reports.open(id, false, 1);
    let Filed::Waiting(id) = reports.file(filing(2), Via::Relay, 2) else {
        panic!("a form consent is not a relay consent");
    };
    reports.open(id, true, 3);
    assert!(reports.relay_consent);
    assert!(Reports::from_json(&reports.to_json()).relay_consent);
    assert_eq!(reports.file(filing(3), Via::Relay, 4), Filed::Send);
    // Once a day per failure, three an hour.
    assert!(matches!(
        reports.file(filing(3), Via::Relay, HOUR_MS),
        Filed::Again(r) if r.url == "u3"
    ));
    assert_eq!(reports.file(filing(4), Via::Relay, 5), Filed::TooMany);
    assert_eq!(
        reports.file(filing(4), Via::Relay, HOUR_MS + 4),
        Filed::Send
    );
}

#[test]
fn at_most_five_reports_wait() {
    let mut reports = Reports::default();
    for n in 0..5 {
        assert!(matches!(
            reports.file(filing(n), Via::Form, 0),
            Filed::Waiting(_)
        ));
    }
    assert_eq!(reports.file(filing(9), Via::Form, 0), Filed::TooMany);
}

#[test]
fn not_now_drops_one_report_and_off_drops_all() {
    let mut reports = Reports::default();
    let Filed::Waiting(a) = reports.file(filing(1), Via::Form, 1) else {
        panic!();
    };
    reports.file(filing(2), Via::Form, 1);
    reports.decline(a);
    assert_eq!(reports.pending().unwrap().filing.title, "t2");
    assert!(!reports.consent);
    reports.set_automatic(false);
    assert!(reports.pending().is_none());
    assert!(reports.open(a, false, 2).is_none() && !reports.consent);
}

#[test]
fn missing_fields_are_refused_and_steps_are_capped() {
    let error = Draft {
        title: "t".into(),
        steps: Vec::new(),
        expected: "e".into(),
        actual: "   ".into(),
        reproducible: Reproducible::Unknown,
        tool: None,
        error: None,
    }
    .validate()
    .unwrap_err();
    assert_eq!(error, "actual is required");
    let capped = Draft {
        title: "t".into(),
        steps: (0..40).map(|i| Step::Note(format!("s{i}"))).collect(),
        expected: "e".into(),
        actual: "a".into(),
        reproducible: Reproducible::Unknown,
        tool: None,
        error: None,
    }
    .validate()
    .unwrap();
    assert_eq!(capped.steps.len(), MAX_STEPS);
}
#[test]
fn text_with_a_letter_before_a_wide_character_never_panics() {
    let r = Redactor::new(Vec::<String>::new(), Vec::<String>::new());
    for input in ["I’ll go", "a…b", "a—b", "a→b", "a😀b", "C:\\Users\\x"] {
        let _ = r.text(input);
    }
}

fn english_draft(title: &str, note: &str, call_result: &str) -> Draft {
    Draft {
        title: title.into(),
        steps: vec![
            Step::Note(note.into()),
            Step::Call {
                tool: "computer".into(),
                arguments: serde_json::from_str(r#"{"text":"打开"}"#).unwrap(),
                result: Some(call_result.into()),
            },
        ],
        expected: "It works".into(),
        actual: "Nothing happened".into(),
        reproducible: Reproducible::Unknown,
        tool: Some("computer".into()),
        error: Some("窗口不存在".into()),
    }
}

#[test]
fn english_prose_with_symbols_and_latin_letters_passes() {
    let d = english_draft(
        "⌘× click on café — naïve ﬁle… it’s 5 px off",
        "Press ⌘V, then wait…",
        "窗口不存在",
    );
    assert!(d.validate().is_ok());
}

#[test]
fn non_english_prose_is_rejected_with_the_field_name() {
    for text in [
        "点击没有反应",
        "クリック",
        "클릭",
        "Клик не работает",
        "a 点 b",
        "Click 点击/拖动",
    ] {
        let mut d = english_draft("t", "n", "r");
        d.title = text.into();
        let e = d.validate().unwrap_err();
        assert!(e.starts_with("title ") && e.contains("English"), "{e}");
        let mut d = english_draft("t", "n", "r");
        d.expected = text.into();
        assert!(d.validate().unwrap_err().starts_with("expected "));
        let mut d = english_draft("t", "n", "r");
        d.actual = text.into();
        assert!(d.validate().unwrap_err().starts_with("actual "));
        let d = english_draft("t", text, "r");
        let e = d.validate().unwrap_err();
        assert!(e.starts_with("steps ") && e.contains("English"), "{e}");
    }
}

#[test]
fn tool_output_and_quoted_literals_match_redaction() {
    let redactor = Redactor::new(Vec::new(), Vec::new());
    let max_fit = format!("Type \"{}a中文\"", "a ".repeat(498));
    for allowed in [
        r#"Typing "你好" drops text and `日本語` too"#,
        "Typing “你好” and '中文' and 「日本語」 drops text",
        max_fit.as_str(),
    ] {
        let d = english_draft(allowed, "Type `你好`", "错误：失败");
        let valid = d.validate().unwrap_or_else(|e| panic!("{allowed}: {e}"));
        let redacted = redactor.text(&valid.title);
        assert!(
            !redacted.chars().any(|c| c.is_alphabetic() && !c.is_ascii()),
            "{allowed} -> {redacted}"
        );
    }

    let too_long = format!("Type \"{}中文\"", "a ".repeat(499));
    let expanded_past_limit = format!("Type \"a.txt {}x中文\"", "x ".repeat(495));
    assert!(redactor.text(&too_long).contains("中文"));
    assert!(redactor.text(&expanded_past_limit).contains("中文"));
    assert!(redactor.text(r#"Type "say \"中文 now""#).contains("中文"));
    for rejected in [
        "Typing \"你好 drops text 点击",
        r#"Type "say \"中文 now""#,
        r#"Type "say \"中文\" now""#,
        "Type \"line one\n中文\"",
        "Type ``中文``",
        too_long.as_str(),
        expanded_past_limit.as_str(),
    ] {
        let d = english_draft("t", rejected, "r");
        assert!(
            d.validate().is_err(),
            "expected rejection for {rejected}, redacted as: {}",
            redactor.text(rejected)
        );
    }
}

#[test]
fn dropped_steps_past_the_cap_are_not_validated() {
    let mut d = english_draft("t", "n", "r");
    d.steps = (0..30).map(|i| Step::Note(format!("Step {i}"))).collect();
    d.steps.push(Step::Note("多余的中文步骤".into()));
    let valid = d.validate().expect("step 31 is truncated away");
    assert_eq!(valid.steps.len(), 30);
}

#[test]
fn validate_redacted_catches_text_exposed_by_session_redactor() {
    let quote_eaten = english_draft(r#"Type "foo 中文""#, "n", "r")
        .validate()
        .expect("passes without session titles");
    let title_redactor = Redactor::new(["Type \"foo".into()], Vec::new());
    assert!(
        title_redactor
            .text(quote_eaten.title.trim())
            .contains("中文")
    );
    assert!(
        quote_eaten
            .validate_redacted(&title_redactor)
            .unwrap_err()
            .starts_with("title ")
    );

    let mut name_expanded = english_draft("t", "n", "r");
    name_expanded.actual = format!("Type \"Sam {}x中文\"", "x ".repeat(496));
    let name_expanded = name_expanded
        .validate()
        .expect("999 inner chars pass without user name expansion");
    let name_redactor = Redactor::new(Vec::new(), Vec::new()).with_name("Sam Someone");
    assert!(name_redactor.text(&name_expanded.actual).contains("中文"));
    assert!(
        name_expanded
            .validate_redacted(&name_redactor)
            .unwrap_err()
            .starts_with("actual ")
    );
}
