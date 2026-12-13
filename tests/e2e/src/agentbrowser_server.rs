use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

use crate::sleep_ms;

pub type Log = Arc<Mutex<Vec<String>>>;

const AGENT_PAGE: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>agentbrowser</title></head>
<body style="font: 16px -apple-system; padding: 24px">
<h1>agentbrowser</h1>
<form id="form" aria-label="agent form">
  <input id="query" aria-label="agent query" placeholder="agent query">
  <button type="submit" aria-label="agent send">Send</button>
</form>
<script>
const log = e => fetch('/log?e=' + encodeURIComponent(e)).catch(() => {});
document.addEventListener('focusin', ev => log('focusin ' + (ev.target.id || ev.target.tagName)), true);
document.getElementById('form').addEventListener('submit', ev => { ev.preventDefault(); log('submit'); });
let last = null;
setInterval(() => {
  const v = document.getElementById('query').value;
  if (last !== v) { last = v; log('value ' + v); }
}, 100);
log('loaded');
</script></body></html>"#;

pub fn serve(log: Log) -> Result<u16> {
    let listener = TcpListener::bind("127.0.0.1:0").context("bind")?;
    let port = listener.local_addr()?.port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let log = log.clone();
            std::thread::spawn(move || {
                answer(stream, &log).ok();
            });
        }
    });
    Ok(port)
}

fn answer(mut stream: TcpStream, log: &Log) -> Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut first = String::new();
    reader.read_line(&mut first)?;
    let mut line = String::new();
    // Only the agents' profile has the cookie the agent page sets: a link
    // that carries it reached the agents' instance.
    let mut agents_cookie = false;
    while reader.read_line(&mut line)? > 2 {
        if line.to_ascii_lowercase().starts_with("cookie:") && line.contains("who=agents") {
            agents_cookie = true;
        }
        line.clear();
    }
    let path = first.split_whitespace().nth(1).unwrap_or("/");
    if let Some(n) = path.strip_prefix("/link?n=") {
        let reached = if agents_cookie { "agents" } else { "user" };
        log.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(format!("link {n} {reached}"));
    }
    let cookie = if path.starts_with("/agent") {
        "Set-Cookie: who=agents; Path=/; Max-Age=600\r\n"
    } else {
        ""
    };
    let body = match path.split_once('?') {
        Some(("/log", query)) => {
            let event = query.strip_prefix("e=").unwrap_or_default();
            log.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(decode(event));
            ""
        }
        _ if path.starts_with("/agent") => AGENT_PAGE,
        _ => "",
    };
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\n{cookie}Connection: close\r\n\r\n{body}",
        body.len()
    )?;
    Ok(())
}

/// Percent-decoding for the page's ASCII events.
fn decode(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match c {
            '%' => {
                let hex: String = chars.by_ref().take(2).collect();
                out.push(u8::from_str_radix(&hex, 16).map_or('?', char::from));
            }
            '+' => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

pub(crate) fn mark(log: &Log) -> usize {
    log.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .len()
}

pub(crate) fn seen_within(log: &Log, from: usize, event: &str, ms: u64) -> bool {
    let started = Instant::now();
    while started.elapsed() < Duration::from_millis(ms) {
        if log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .skip(from)
            .any(|e| e == event)
        {
            return true;
        }
        sleep_ms(100);
    }
    false
}

pub(crate) fn since(log: &Log, from: usize) -> Vec<String> {
    log.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .skip(from)
        .cloned()
        .collect()
}
