mod cancellation;
mod completeness;
mod displays_and_windows;
mod launch;
mod published_lists;
mod screen;
mod takeover;
mod turns;

use crate::control::{Control, Object};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::sync::Arc;

fn args(value: Value) -> Object {
    let Value::Object(object) = value else {
        panic!("a tool's arguments are a JSON object: {value}");
    };
    object
}

fn first_text(content: &[Value]) -> &str {
    content[0]["text"].as_str().unwrap()
}

type ScriptStep = (&'static str, Result<Value, &'static str>);
type RecordedCalls = Arc<Mutex<Vec<(String, Value)>>>;

fn methods(calls: &RecordedCalls) -> Vec<String> {
    calls
        .lock()
        .iter()
        .map(|(method, _)| method.clone())
        .collect()
}

fn scripted(script: Vec<ScriptStep>) -> (Control, RecordedCalls) {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let called = Arc::new(Mutex::new(Vec::new()));
    let script = Arc::new(Mutex::new(script.into_iter().peekable()));
    let seen = called.clone();
    let link = crate::control::AppLink::InProcess(Arc::new(move || {
        let (host_writes, app_reads) = tokio::io::duplex(1 << 16);
        let (mut app_writes, host_reads) = tokio::io::duplex(1 << 16);
        let (script, seen) = (script.clone(), seen.clone());
        tokio::spawn(async move {
            let mut lines = BufReader::new(app_reads).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let request: Value = serde_json::from_str(&line).unwrap();
                let method = request["method"].as_str().unwrap().to_string();
                seen.lock()
                    .push((method.clone(), request["params"].clone()));
                let next = {
                    let mut steps = script.lock();
                    match steps.peek() {
                        Some((m, _)) if *m == method => Ok(steps.next().unwrap().1),
                        expected => Err(expected.map_or("<end of script>", |(m, _)| *m)),
                    }
                };
                let id = &request["id"];
                let reply = match next {
                    Ok(Ok(result)) => json!({ "id": id, "result": result }),
                    Ok(Err(message)) => {
                        let error = if message.starts_with('{') {
                            serde_json::from_str(message).unwrap()
                        } else {
                            let (code, message) =
                                message.split_once('|').unwrap_or(("not_found", message));
                            json!({ "code": code, "message": message })
                        };
                        json!({ "id": id, "error": error })
                    }
                    Err(expected) => json!({
                        "id": id,
                        "error": {
                            "code": "failed",
                            "message": format!("unexpected control call {method} (expected {expected})")
                        }
                    }),
                };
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
    (Control::new(link, Arc::default()), called)
}

fn shot() -> Value {
    json!({ "data": "AAAA", "mimeType": "image/png" })
}

fn wait_output(root: Option<usize>, reply: Value) -> String {
    super::elements::wait_output(3, 5, root, &args(reply), None).0
}
