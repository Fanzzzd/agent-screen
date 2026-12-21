mod cancellation;
mod completeness;
mod displays_and_windows;
mod launch;
mod published_lists;
mod screen;
mod takeover;
mod turns;

use crate::control::{Control, Object};
use serde_json::{Value, json};

fn args(value: Value) -> Object {
    let Value::Object(object) = value else {
        panic!("a tool's arguments are a JSON object: {value}");
    };
    object
}

/// A fake app that answers the scripted methods in order, and `{}` to
/// anything else (hello and the like). A scripted `Err` is the app's
/// error reply. Keeps the scripted methods it was called with.
fn scripted(
    script: Vec<(&'static str, Result<Value, &'static str>)>,
) -> (Control, std::sync::Arc<parking_lot::Mutex<Vec<String>>>) {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let called = std::sync::Arc::new(parking_lot::Mutex::new(Vec::new()));
    let script = std::sync::Arc::new(parking_lot::Mutex::new(
        script
            .into_iter()
            .collect::<std::collections::VecDeque<_>>(),
    ));
    let seen = called.clone();
    let link = crate::control::AppLink::InProcess(std::sync::Arc::new(move || {
        let (host_writes, app_reads) = tokio::io::duplex(1 << 16);
        let (mut app_writes, host_reads) = tokio::io::duplex(1 << 16);
        let (script, seen) = (script.clone(), seen.clone());
        tokio::spawn(async move {
            let mut lines = BufReader::new(app_reads).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let request: Value = serde_json::from_str(&line).unwrap();
                let method = request["method"].as_str().unwrap().to_string();
                let next = {
                    let mut script = script.lock();
                    match script.front() {
                        Some((m, _)) if *m == method => script.pop_front().map(|(_, r)| r),
                        _ => None,
                    }
                };
                let reply = match next {
                    Some(Ok(result)) => {
                        seen.lock().push(method);
                        json!({ "id": request["id"], "result": result })
                    }
                    Some(Err(message)) => {
                        seen.lock().push(method);
                        {
                            // "code|message" picks the error's code; a JSON
                            // object is the whole error.
                            if message.starts_with('{') {
                                let error: Value = serde_json::from_str(message).unwrap();
                                json!({ "id": request["id"], "error": error })
                            } else {
                                let (code, message) =
                                    message.split_once('|').unwrap_or(("not_found", message));
                                json!({ "id": request["id"], "error": { "code": code, "message": message } })
                            }
                        }
                    }
                    None => json!({ "id": request["id"], "result": {} }),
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
    (Control::new(link, std::sync::Arc::default()), called)
}

fn shot() -> Value {
    json!({ "data": "AAAA", "mimeType": "image/png" })
}
