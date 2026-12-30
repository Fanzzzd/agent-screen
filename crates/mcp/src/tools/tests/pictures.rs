//! Which pictures a call tells the app its session has, over the MCP
//! connection that carries them.

use super::cancellation::{GatedApp, gated_app};
use super::shot;
use crate::host::{self, Client};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt, DuplexStream, ReadBuf};

const SCREENSHOT: &str = "screenshot";

/// A line the host finds as it next looks for input, which wakes nothing.
type Quiet = Arc<Mutex<Option<String>>>;

struct HostReads {
    stream: DuplexStream,
    quiet: Quiet,
}

impl AsyncRead for HostReads {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        if let Some(line) = self.quiet.lock().take() {
            buf.put_slice(line.as_bytes());
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}

/// An MCP client and the app its host reaches. `buffer` is what the host can
/// write before the client reads.
struct McpClient {
    app: GatedApp,
    to_host: DuplexStream,
    quiet: Quiet,
    from_host: DuplexStream,
}

impl McpClient {
    async fn new(app: GatedApp, buffer: usize) -> Self {
        let (to_host, stream) = tokio::io::duplex(1 << 16);
        let quiet = Quiet::default();
        let host_reads = HostReads {
            stream,
            quiet: quiet.clone(),
        };
        let (host_writes, from_host) = tokio::io::duplex(buffer);
        let link = app.link.clone();
        tokio::spawn(async move {
            let client = Client::this_process();
            host::serve(host_reads, host_writes, client, link, Arc::default()).await
        });
        let mut client = Self {
            app,
            to_host,
            quiet,
            from_host,
        };
        client
            .send(
                json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{
                "protocolVersion":"2025-06-18","capabilities":{},
                "clientInfo":{"name":"test","version":"1"}}}),
            )
            .await;
        client.answer(0).await;
        client
            .send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
            .await;
        client
    }

    async fn send(&mut self, message: Value) {
        let line = format!("{message}\n");
        self.to_host.write_all(line.as_bytes()).await.unwrap();
    }

    async fn call(&mut self, id: u64, mut arguments: Value) {
        arguments["display_id"] = json!(7);
        self.send(json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
            "params":{"name":"computer","arguments":arguments}}))
            .await;
    }

    async fn look(&mut self, id: u64) {
        self.call(id, json!({"action":"screenshot"})).await;
    }

    async fn click(&mut self, id: u64) {
        self.call(
            id,
            json!({"action":"left_click","coordinate":[1,1],"screenshot":false}),
        )
        .await;
    }

    async fn cancel(&mut self, id: u64) {
        self.send(cancelled(id)).await;
    }

    /// The next answer, which has no note for the host in it.
    async fn next(&mut self) -> Value {
        let mut line = Vec::new();
        while line.last() != Some(&b'\n') {
            line.push(self.from_host.read_u8().await.unwrap());
        }
        let answer: Value = serde_json::from_slice(&line).unwrap();
        assert!(answer["result"].get("_meta").is_none(), "{answer}");
        answer
    }

    async fn answer(&mut self, id: u64) {
        while self.next().await["id"] != id {}
    }

    async fn arrived(&mut self, method: &str) {
        while self.app.arrived_rx.recv().await.unwrap() != method {}
    }

    fn said(&self, method: &str) -> Vec<Value> {
        let requests = self.app.requests.lock();
        let of = requests.iter().filter(|(m, _)| m == method);
        of.map(|(_, params)| params["sawShots"].clone()).collect()
    }
}

fn cancelled(id: u64) -> Value {
    json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":id}})
}

fn picture(id: u64) -> Value {
    let mut reply = shot();
    reply["shotId"] = json!(id);
    reply
}

const ROOMY: usize = 1 << 16;

#[tokio::test]
async fn a_picture_that_was_sent_goes_with_the_next_call() {
    let mut client = McpClient::new(gated_app(SCREENSHOT, picture(41)), ROOMY).await;
    client.app.release.notify_one();
    client.look(1).await;
    client.answer(1).await;
    client.click(2).await;
    client.answer(2).await;
    assert_eq!(client.said(SCREENSHOT), [json!([])]);
    assert_eq!(client.said("click"), [json!([41])]);
    // The next one takes its place.
    client.look(3).await;
    client.answer(3).await;
    client.click(4).await;
    client.answer(4).await;
    assert_eq!(client.said("click")[1], json!([44]));
}

#[tokio::test]
async fn a_picture_is_not_seen_while_its_answer_is_being_written() {
    let mut client = McpClient::new(gated_app(SCREENSHOT, picture(42)), 64).await;
    client.app.release.notify_one();
    client.look(1).await;
    // The rest of the answer waits for the client to read.
    assert_eq!(client.from_host.read_u8().await.unwrap(), b'{');
    client.click(2).await;
    client.arrived("click").await;
    assert_eq!(client.said("click"), [Value::Null]);
    // The client drops the answer it did not finish reading.
    client.cancel(1).await;
    while client.from_host.read_u8().await.unwrap() != b'\n' {}
    client.answer(2).await;
    client.click(3).await;
    client.answer(3).await;
    assert_eq!(client.said("click"), [Value::Null, Value::Null]);
}

/// The tool ended with its picture, but rmcp reads the client's cancel
/// before that answer and drops it. rmcp takes either first at random, so
/// this goes on until it dropped some.
#[tokio::test]
async fn an_answer_dropped_after_its_tool_ended_is_not_seen() {
    let mut dropped = 0;
    for _ in 0..200 {
        let mut client = McpClient::new(gated_app(SCREENSHOT, picture(43)), ROOMY).await;
        client.look(1).await;
        client.arrived(SCREENSHOT).await;
        // Nothing but the tool's answer wakes the host to read this.
        *client.quiet.lock() = Some(format!("{}\n", cancelled(1)));
        client.app.release.notify_one();
        while client.quiet.lock().is_some() {
            tokio::task::yield_now().await;
        }
        client.click(2).await;
        dropped += usize::from(client.next().await["id"] == 2);
        client.click(3).await;
        client.answer(3).await;
        assert_eq!(client.said("click"), [Value::Null, Value::Null]);
        if dropped == 8 {
            return;
        }
    }
    panic!("rmcp dropped {dropped} of 200 answers");
}

#[tokio::test]
async fn a_cancelled_screenshot_leaves_the_one_beside_it_seen() {
    let mut client = McpClient::new(gated_app(SCREENSHOT, picture(45)), ROOMY).await;
    client.look(1).await;
    client.arrived(SCREENSHOT).await;
    // The app holds the first; the second gets 44 at once.
    client.look(2).await;
    client.answer(2).await;
    client.app.release.notify_one();
    client.answer(1).await;
    client.click(3).await;
    client.answer(3).await;
    client.cancel(1).await;
    client.click(4).await;
    client.answer(4).await;
    let mut both: Vec<u64> = serde_json::from_value(client.said("click")[0].clone()).unwrap();
    both.sort_unstable();
    assert_eq!(both, [44, 45]);
    assert_eq!(client.said("click")[1], json!([44]));
}

#[tokio::test]
async fn a_click_sent_beside_a_screenshot_does_not_claim_its_picture() {
    let mut client = McpClient::new(gated_app(SCREENSHOT, picture(46)), ROOMY).await;
    client.look(1).await;
    client
        .call(
            2,
            json!({"action":"left_click","coordinate":[1,1],"screenshot":false,
            "then":[{"action":"wait","duration":0.3},{"action":"left_click","coordinate":[1,1]}]}),
        )
        .await;
    client.arrived("click").await;
    client.app.release.notify_one();
    client.answer(2).await;
    assert_eq!(client.said("click"), [Value::Null, Value::Null]);
    client.click(3).await;
    client.answer(3).await;
    assert_eq!(client.said("click")[2], json!([46]));
}
