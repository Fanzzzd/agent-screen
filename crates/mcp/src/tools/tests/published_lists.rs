//! The website, llms.txt, README.md and docs/clients.md list the MCP tools
//! and clients by hand. `definitions()` and `install::CLIENTS` are the
//! source of truth: these tests fail when a published list, count or
//! sitemap date drifts from them. When a tool or client changes, update
//! the files these tests name, then run
//! `cargo test -p agent-screen-mcp --lib published_lists`.

use crate::install::CLIENTS;
use crate::tools::definitions;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

const PUBLIC: &str = "apps/website/public";
const MCP_CLIENTS: &str = "apps/website/public/mcp-clients/index.html";
const LLMS_FULL: &str = "apps/website/public/llms-full.txt";
const README: &str = "README.md";
const CLIENTS_DOC: &str = "docs/clients.md";
const SITEMAP: &str = "apps/website/public/sitemap.xml";

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(file: &str) -> String {
    fs_err::read_to_string(repo().join(file))
        .unwrap_or_else(|e| panic!("read {file}: {e}"))
        .replace("\r\n", "\n")
}

fn tool_names() -> BTreeSet<String> {
    definitions()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_string())
        .collect()
}

fn client_ids() -> BTreeSet<String> {
    CLIENTS.iter().map(|c| c.id.to_string()).collect()
}

/// The text from the first `start` up to the next `end` after it.
fn between<'a>(file: &str, text: &'a str, start: &str, end: &str) -> &'a str {
    let from = text
        .find(start)
        .unwrap_or_else(|| panic!("{file}: no {start:?} marker"));
    let rest = &text[from + start.len()..];
    &rest[..rest.find(end).unwrap_or(rest.len())]
}

/// Every `name` in backticks in `text`.
fn backticked(text: &str) -> Vec<String> {
    text.split('`')
        .skip(1)
        .step_by(2)
        .map(str::to_string)
        .collect()
}

/// The cells of the rows of a Markdown table, header and separator dropped.
fn table_rows(text: &str) -> Vec<Vec<String>> {
    text.lines()
        .map(str::trim)
        .filter(|line| line.starts_with('|'))
        .skip(2)
        .map(|line| {
            line.trim_matches('|')
                .split('|')
                .map(|cell| cell.trim().to_string())
                .collect()
        })
        .collect()
}

fn assert_same(file: &str, what: &str, source: &str, found: &[String], code: &BTreeSet<String>) {
    let set: BTreeSet<String> = found.iter().cloned().collect();
    let missing: Vec<_> = code.difference(&set).collect();
    let extra: Vec<_> = set.difference(code).collect();
    assert!(
        missing.is_empty() && extra.is_empty() && set.len() == found.len(),
        "{file} lists {} {what} {found:?}, but {source} has {} {code:?}. \
         Missing: {missing:?}. Not in the code: {extra:?}.",
        found.len(),
        code.len(),
    );
}

#[test]
fn mcp_clients_page_lists_every_tool_in_cards_that_count_right() {
    let page = read(MCP_CLIENTS);
    let section = between(MCP_CLIENTS, &page, r#"<section id="tools">"#, "</section>");
    let mut found = Vec::new();
    for card in section.split(r#"<div class="tool-card">"#).skip(1) {
        let names: Vec<String> = card
            .split("<li><code>")
            .skip(1)
            .map(|item| item[..item.find("</code>").unwrap()].to_string())
            .collect();
        let count = between(MCP_CLIENTS, card, r#"<span class="tool-count">"#, "</span>");
        assert_eq!(
            count.parse::<usize>().ok(),
            Some(names.len()),
            "{MCP_CLIENTS}: a tool card says {count} tools but lists {names:?}"
        );
        found.extend(names);
    }
    assert_same(MCP_CLIENTS, "tools", "definitions()", &found, &tool_names());
}

#[test]
fn llms_full_lists_every_tool() {
    let text = read(LLMS_FULL);
    let heading = text
        .lines()
        .find(|line| line.starts_with("### The ") && line.ends_with(" tools"))
        .unwrap_or_else(|| panic!("{LLMS_FULL}: no \"### The N tools\" heading"));
    let section = between(LLMS_FULL, &text, heading, "\n## ");
    let found: Vec<String> = section
        .lines()
        .filter_map(|line| line.strip_prefix("- `"))
        .flat_map(|line| backticked(&format!("`{}", &line[..line.find("`:").unwrap_or(0)])))
        .collect();
    assert_same(LLMS_FULL, "tools", "definitions()", &found, &tool_names());
}

#[test]
fn readme_lists_every_tool() {
    for (file, header) in [
        (README, "| Area | Tools | Purpose |"),
        ("README.zh-CN.md", "| 分类 | 工具 | 用途 |"),
    ] {
        let text = read(file);
        let table = between(file, &text, header, "\n\n");
        let found: Vec<String> = table_rows(&format!("|{table}"))
            .iter()
            .flat_map(|row| backticked(&row[1]))
            .collect();
        assert_same(file, "tools", "definitions()", &found, &tool_names());
    }
}

#[test]
fn published_client_lists_match_the_registry() {
    let code = client_ids();

    let page = read(MCP_CLIENTS);
    let found: Vec<String> = page
        .lines()
        .filter(|line| line.trim_start().starts_with("<pre><code>"))
        .filter_map(|line| line.split("mcp install --client ").nth(1))
        .map(|rest| rest[..rest.find('<').unwrap()].to_string())
        .collect();
    assert_same(MCP_CLIENTS, "clients", "install::CLIENTS", &found, &code);
    // Each Copy button above a command copies that same command.
    let copied: Vec<String> = page
        .lines()
        .filter(|line| line.contains("<span>Install just this client</span>"))
        .filter_map(|line| line.split("mcp install --client ").nth(1))
        .map(|rest| rest[..rest.find('"').unwrap()].to_string())
        .collect();
    assert_eq!(
        copied, found,
        "{MCP_CLIENTS}: the Copy buttons install {copied:?}, but the commands shown are {found:?}"
    );

    let doc = read(CLIENTS_DOC);
    let table = between(CLIENTS_DOC, &doc, "| Client | `--client` id |", "\n\n");
    let found: Vec<String> = table_rows(&format!("|\n{table}"))
        .iter()
        .map(|row| backticked(&row[1]).remove(0))
        .collect();
    assert_same(CLIENTS_DOC, "clients", "install::CLIENTS", &found, &code);

    let text = read(LLMS_FULL);
    let section = between(LLMS_FULL, &text, " clients\n", "\n\n\n");
    let table = between(LLMS_FULL, section, "| Client | --client id |", "\n\n");
    let found: Vec<String> = table_rows(&format!("|\n{table}"))
        .iter()
        .map(|row| row[1].clone())
        .collect();
    assert_same(LLMS_FULL, "clients", "install::CLIENTS", &found, &code);
}

/// `N tools`, `N MCP tools`, `N clients`, `N MCP clients` and `N AI
/// clients` in `text`, with the line each is on.
fn stated_counts(text: &str) -> Vec<(usize, usize, &'static str)> {
    let mut counts = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let bytes = line.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if !bytes[i].is_ascii_digit()
                || (i > 0
                    && (bytes[i - 1].is_ascii_alphanumeric() || b".-_#/".contains(&bytes[i - 1])))
            {
                i += 1;
                continue;
            }
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            let before = &line[..start];
            let after = &line[i..];
            // "the other 13 supported clients" counts the rest, not all.
            let noun = if before.ends_with("other ") {
                None
            } else {
                ["tools", "clients", "Clients"].into_iter().find(|noun| {
                    [" ", " MCP ", " AI ", " supported ", " supported MCP "]
                        .iter()
                        .any(|gap| after.starts_with(&format!("{gap}{noun}")))
                        // "Supported clients (14)"
                        || (before.ends_with(&format!("{noun} (")) && after.starts_with(')'))
                })
            };
            if let Some(noun) = noun {
                let n = line[start..i].parse().unwrap();
                counts.push((
                    index + 1,
                    n,
                    if noun == "tools" { "tools" } else { "clients" },
                ));
            }
        }
    }
    counts
}

fn published_files() -> Vec<String> {
    fn walk(dir: &Path, root: &Path, out: &mut Vec<String>) {
        for entry in fs_err::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, root, out);
            } else if matches!(
                path.extension().and_then(|e| e.to_str()),
                Some("html" | "txt")
            ) {
                let relative = path.strip_prefix(root).unwrap();
                out.push(relative.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    let root = repo();
    let mut files = Vec::new();
    walk(&root.join(PUBLIC), &root, &mut files);
    files.extend([README.to_string(), CLIENTS_DOC.to_string()]);
    files.sort();
    files
}

#[test]
fn every_stated_tool_and_client_count_matches_the_code() {
    let tools = definitions().len();
    let clients = CLIENTS.len();
    let mut wrong = Vec::new();
    let mut seen = BTreeSet::new();
    for file in published_files() {
        for (line, n, noun) in stated_counts(&read(&file)) {
            seen.insert((file.clone(), noun));
            let (code, source) = match noun {
                "tools" => (tools, "definitions()"),
                _ => (clients, "install::CLIENTS"),
            };
            if n != code {
                wrong.push(format!(
                    "{file}:{line} says {n} {noun}, but {source} has {code}"
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    // The scan must still see the counts it is here for.
    for (file, noun) in [
        (MCP_CLIENTS, "tools"),
        (MCP_CLIENTS, "clients"),
        ("apps/website/public/virtual-display/index.html", "tools"),
        ("apps/website/public/llms.txt", "tools"),
        ("apps/website/public/llms.txt", "clients"),
        (LLMS_FULL, "tools"),
        (LLMS_FULL, "clients"),
        (CLIENTS_DOC, "tools"),
    ] {
        assert!(
            seen.contains(&(file.to_string(), noun)),
            "{file} no longer states a count of {noun}; update this test's list"
        );
    }
}

#[test]
fn stated_counts_skip_versions_and_other_numbers() {
    let text = "all 20 MCP tools\n14 AI Clients\nv0.1.52 tools\nand 11 other MCP clients\n4 agents\n(18 tools)\n\
                up to 14 supported clients\nthe other 13 supported clients\nSupported clients (12): a\nversion (3)";
    assert_eq!(
        stated_counts(text),
        vec![
            (1, 20, "tools"),
            (2, 14, "clients"),
            (6, 18, "tools"),
            (7, 14, "clients"),
            (9, 12, "clients"),
        ]
    );
}

/// `2026-12-13` as the pages write it: `Dec 13, 2026`.
fn written_date(iso: &str) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let parts: Vec<usize> = iso.split('-').map(|p| p.parse().unwrap()).collect();
    format!("{} {}, {}", MONTHS[parts[1] - 1], parts[2], parts[0])
}

/// Each sitemap `lastmod` is the page's `dateModified`, and the page's
/// visible "Updated" date says the same.
#[test]
fn sitemap_dates_match_the_pages() {
    let sitemap = read(SITEMAP);
    for url in sitemap.split("<url>").skip(1) {
        let loc = between(SITEMAP, url, "<loc>https://agentscreen.app/", "</loc>");
        let lastmod = between(SITEMAP, url, "<lastmod>", "</lastmod>");
        let file = format!("{PUBLIC}/{loc}index.html");
        let page = read(&file);
        let modified = between(&file, &page, r#""dateModified": ""#, "\"");
        assert_eq!(
            lastmod, modified,
            "{SITEMAP} says {loc:?} changed {lastmod}, but {file} says dateModified {modified}"
        );
        if let Some(at) = page.find("Updated <time datetime=\"") {
            let shown = between(&file, &page[at..], "datetime=\"", "\"");
            assert_eq!(
                shown, modified,
                "{file} shows Updated {shown}, but its dateModified is {modified}"
            );
            let text = between(&file, &page[at..], "\">", "</time>");
            assert_eq!(
                text,
                written_date(modified),
                "{file} shows Updated {text:?}, but its dateModified is {modified}"
            );
        }
    }
}
