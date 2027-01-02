//! Pure Sway IPC binary framing and tree JSON parsing.
//!
//! Protocol specification: `man 7 sway-ipc`.
//! Packet header: 6-byte magic `i3-ipc` + u32 LE payload length + u32 LE message type.

use serde_json::Value;
use std::io::Read;
#[cfg(target_os = "linux")]
use std::io::Write;

pub(crate) const MAGIC: &[u8; 6] = b"i3-ipc";
#[cfg(target_os = "linux")]
pub(crate) const MSG_RUN_COMMAND: u32 = 0;
#[cfg(target_os = "linux")]
pub(crate) const MSG_GET_OUTPUTS: u32 = 3;
pub(crate) const MSG_GET_TREE: u32 = 4;

const MAX_REPLY_BYTES: usize = 32 * 1024 * 1024;

/// A top-level window discovered inside a headless Sway compositor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SwayWindow {
    pub id: i64,
    pub pid: i32,
    pub app_id: String,
    pub title: String,
    pub focused: bool,
    pub floating: bool,
    pub visible: bool,
    /// Outer container bounds in compositor coordinates.
    pub rect: (i32, i32, i32, i32),
    /// Content origin offset (`deco_rect.height` for SSD windows).
    pub content_origin: (i32, i32),
}

/// Encode a single Sway IPC request frame.
pub(crate) fn encode_frame(msg_type: u32, payload: &[u8]) -> anyhow::Result<Vec<u8>> {
    let len = u32::try_from(payload.len())
        .map_err(|_| anyhow::anyhow!("sway IPC payload exceeds u32 length"))?;
    let mut out = Vec::with_capacity(14 + payload.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&msg_type.to_le_bytes());
    out.extend_from_slice(payload);
    Ok(out)
}

/// Decode a single Sway IPC reply frame from a blocking stream.
pub(crate) fn read_frame(reader: &mut impl Read) -> anyhow::Result<(u32, Vec<u8>)> {
    let mut header = [0u8; 14];
    reader.read_exact(&mut header)?;
    if &header[0..6] != MAGIC {
        anyhow::bail!("invalid sway IPC header magic");
    }
    let len = u32::from_le_bytes([header[6], header[7], header[8], header[9]]) as usize;
    let msg_type = u32::from_le_bytes([header[10], header[11], header[12], header[13]]);
    if len > MAX_REPLY_BYTES {
        anyhow::bail!("sway IPC reply too large ({len} bytes)");
    }
    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload)?;
    Ok((msg_type, payload))
}

/// Perform one synchronous request/response exchange on a connected stream.
#[cfg(target_os = "linux")]
pub(crate) fn exchange(
    stream: &mut (impl Read + Write),
    msg_type: u32,
    payload: &[u8],
) -> anyhow::Result<Value> {
    let frame = encode_frame(msg_type, payload)?;
    stream.write_all(&frame)?;
    stream.flush()?;
    let (_reply_type, body) = read_frame(stream)?;
    let parsed: Value = serde_json::from_slice(&body)?;
    Ok(parsed)
}

/// Extract all visible leaf windows from a `GET_TREE` JSON response.
pub(crate) fn parse_windows(tree: &Value) -> Vec<SwayWindow> {
    let mut out = Vec::new();
    collect_windows(tree, false, &mut out);
    out
}

/// The window a click at `at` lands in. Sway lists floating windows bottom to
/// top, and all of them above the tiled ones.
#[cfg(target_os = "linux")]
pub(crate) fn window_at(windows: &[SwayWindow], at: (f64, f64)) -> Option<i64> {
    let covers = |w: &&SwayWindow| w.visible && point_in_rect(w.rect, at.0, at.1);
    let on_top = windows.iter().filter(covers).rfind(|w| w.floating);
    on_top.or_else(|| windows.iter().find(covers)).map(|w| w.id)
}

#[cfg(target_os = "linux")]
pub(crate) fn point_in_rect(rect: (i32, i32, i32, i32), x: f64, y: f64) -> bool {
    let (rx, ry, rw, rh) = rect;
    rw > 0
        && rh > 0
        && x >= f64::from(rx)
        && x < f64::from(rx + rw)
        && y >= f64::from(ry)
        && y < f64::from(ry + rh)
}

fn collect_windows(node: &Value, floating_ancestor: bool, out: &mut Vec<SwayWindow>) {
    let node_type = node.get("type").and_then(Value::as_str).unwrap_or("");
    let is_floating = floating_ancestor || node_type == "floating_con";
    let pid = node
        .get("pid")
        .and_then(Value::as_i64)
        .and_then(|p| i32::try_from(p).ok())
        .unwrap_or(0);

    if (node_type == "con" || node_type == "floating_con") && pid > 0 {
        let id = node.get("id").and_then(Value::as_i64).unwrap_or(0);
        let title = node
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let app_id = node
            .get("app_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                node.get("window_properties")
                    .and_then(|p| p.get("class").or_else(|| p.get("instance")))
                    .and_then(Value::as_str)
            })
            .unwrap_or("unknown")
            .to_string();
        let focused = node.get("focused").and_then(Value::as_bool) == Some(true);
        let visible = node.get("visible").and_then(Value::as_bool).unwrap_or(true);
        let rect = parse_rect(node.get("rect"));
        let window_rect = parse_rect(node.get("window_rect"));
        let deco_rect = parse_rect(node.get("deco_rect"));
        let content_x = rect.0 + window_rect.0;
        let content_y = rect.1 + deco_rect.3 + window_rect.1;

        out.push(SwayWindow {
            id,
            pid,
            app_id,
            title,
            focused,
            floating: is_floating,
            visible,
            rect,
            content_origin: (content_x, content_y),
        });
    }

    for key in ["nodes", "floating_nodes"] {
        if let Some(children) = node.get(key).and_then(Value::as_array) {
            for child in children {
                collect_windows(child, is_floating || key == "floating_nodes", out);
            }
        }
    }
}

fn parse_rect(value: Option<&Value>) -> (i32, i32, i32, i32) {
    let Some(obj) = value.and_then(Value::as_object) else {
        return (0, 0, 0, 0);
    };
    let field = |k: &str| {
        obj.get(k)
            .and_then(Value::as_i64)
            .and_then(|v| i32::try_from(v).ok())
            .unwrap_or(0)
    };
    (field("x"), field("y"), field("width"), field("height"))
}

/// Extract the first active headless output name from `GET_OUTPUTS`.
pub(crate) fn parse_primary_output(outputs: &Value) -> Option<(String, u32, u32)> {
    let arr = outputs.as_array()?;
    let output = arr
        .iter()
        .find(|o| {
            o.get("name")
                .and_then(Value::as_str)
                .is_some_and(|n| n.starts_with("HEADLESS-"))
        })
        .or_else(|| arr.first())?;
    let name = output.get("name")?.as_str()?.to_string();
    let rect = parse_rect(output.get("rect"));
    let width = u32::try_from(rect.2.max(1)).unwrap_or(1280);
    let height = u32::try_from(rect.3.max(1)).unwrap_or(800);
    Some((name, width, height))
}

/// Check that every command result in a `RUN_COMMAND` JSON array succeeded.
pub(crate) fn check_command_reply(reply: &Value) -> anyhow::Result<()> {
    let Some(results) = reply.as_array() else {
        anyhow::bail!("unexpected sway command reply: {reply}");
    };
    for item in results {
        if item.get("success").and_then(Value::as_bool) != Some(true) {
            let err = item
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("command failed");
            anyhow::bail!("sway command failed: {err}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn frame_round_trip() {
        let encoded = encode_frame(MSG_GET_TREE, b"hello").expect("encode");
        let mut slice = encoded.as_slice();
        let (msg_type, body) = read_frame(&mut slice).expect("decode");
        assert_eq!(msg_type, MSG_GET_TREE);
        assert_eq!(body, b"hello");
    }

    #[test]
    fn parses_floating_and_tiled_windows_with_content_origin() {
        let tree = json!({
            "type": "root",
            "nodes": [{
                "type": "output",
                "name": "HEADLESS-1",
                "nodes": [{
                    "type": "workspace",
                    "nodes": [{
                        "type": "con",
                        "id": 42,
                        "pid": 1001,
                        "app_id": "org.gnome.TextEditor",
                        "name": "Untitled",
                        "focused": true,
                        "rect": { "x": 10, "y": 20, "width": 800, "height": 600 },
                        "deco_rect": { "x": 0, "y": 0, "width": 800, "height": 0 },
                        "window_rect": { "x": 1, "y": 1, "width": 798, "height": 598 },
                        "nodes": []
                    }],
                    "floating_nodes": [{
                        "type": "floating_con",
                        "id": 99,
                        "pid": 2002,
                        "window_properties": { "class": "XTerm" },
                        "name": "xterm",
                        "focused": false,
                        "rect": { "x": 50, "y": 60, "width": 400, "height": 300 },
                        "deco_rect": { "x": 0, "y": 0, "width": 400, "height": 25 },
                        "window_rect": { "x": 0, "y": 0, "width": 400, "height": 275 },
                        "nodes": []
                    }]
                }]
            }]
        });
        let windows = parse_windows(&tree);
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].id, 42);
        assert_eq!(windows[0].app_id, "org.gnome.TextEditor");
        assert_eq!(windows[0].content_origin, (11, 21));
        assert!(!windows[0].floating);

        assert_eq!(windows[1].id, 99);
        assert_eq!(windows[1].app_id, "XTerm");
        assert_eq!(windows[1].content_origin, (50, 85));
        assert!(windows[1].floating);
    }

    #[test]
    fn parses_primary_headless_output() {
        let outputs = json!([
            { "name": "HEADLESS-1", "rect": { "x": 0, "y": 0, "width": 1440, "height": 900 } }
        ]);
        assert_eq!(
            parse_primary_output(&outputs),
            Some(("HEADLESS-1".into(), 1440, 900))
        );
        check_command_reply(&json!([{ "success": true }])).expect("ok reply");
        assert!(check_command_reply(&json!([{ "success": false, "error": "bad" }])).is_err());
    }
}
