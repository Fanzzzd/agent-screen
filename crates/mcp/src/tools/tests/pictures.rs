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

    /// The app does not say that this outdates the client's pictures.
    async fn point(&mut self, id: u64) {
        self.call(
            id,
            json!({"action":"mouse_move","coordinate":[1,1],"screenshot":false}),
        )
        .await;
        self.answer(id).await;
    }

    async fn cancel(&mut self, id: u64) {
        self.send(cancelled(id)).await;
    }

    async fn next(&mut self) -> Value {
        serde_json::from_slice(&self.rest_of_line().await).unwrap()
    }

    async fn rest_of_line(&mut self) -> Vec<u8> {
        let mut line = Vec::new();
        while line.last() != Some(&b'\n') {
            line.push(self.from_host.read_u8().await.unwrap());
        }
        line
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
    // What that click changed, the picture no longer shows.
    client.click(5).await;
    client.answer(5).await;
    assert_eq!(client.said("click")[2], json!([]));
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
    assert_eq!(client.said("click"), [json!([])]);
    // The client drops the answer it did not finish reading.
    client.cancel(1).await;
    client.rest_of_line().await;
    client.answer(2).await;
    client.click(3).await;
    client.answer(3).await;
    assert_eq!(client.said("click"), [json!([]), json!([])]);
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
        assert_eq!(client.said("click"), [json!([]), json!([])]);
        if dropped == 8 {
            return;
        }
    }
    panic!("rmcp dropped {dropped} of 200 answers");
}

/// The runtime runs tasks in the order they wake: the host reads the click,
/// then the last byte of the answer goes out, then the click's own task
/// starts.
#[tokio::test]
async fn a_click_the_host_has_read_does_not_claim_a_picture_sent_before_it_starts() {
    async fn asked(buffer: usize) -> McpClient {
        let mut client = McpClient::new(gated_app(SCREENSHOT, picture(47)), buffer).await;
        client.app.release.notify_one();
        client.look(1).await;
        client
    }
    let answer = asked(ROOMY).await.rest_of_line().await.len();
    let mut client = asked(answer - 2).await;
    client.from_host.read_u8().await.unwrap();
    // The host fills the room that made, and has one byte left to write.
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    client.click(2).await;
    let mut most = vec![0; answer - 2];
    client.from_host.read_exact(&mut most).await.unwrap();
    client.arrived("click").await;
    assert_eq!(client.rest_of_line().await, b"\n");
    client.answer(2).await;
    client.click(3).await;
    client.answer(3).await;
    assert_eq!(client.said("click"), [json!([]), json!([47])]);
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
    client.point(3).await;
    client.cancel(1).await;
    client.point(4).await;
    assert_eq!(client.said("move"), [json!([44, 45]), json!([44])]);
}

#[tokio::test]
async fn screenshots_cancelled_once_sent_give_back_the_last_one_that_was_not() {
    for (cancels, seen) in [
        (vec![2, 3], [vec![45], vec![40]]),
        (vec![3, 2], [vec![44], vec![40]]),
        (vec![3, 3, 2, 3, 2], [vec![44], vec![40]]),
    ] {
        let mut client = McpClient::new(gated_app(SCREENSHOT, picture(40)), ROOMY).await;
        client.app.release.notify_one();
        for id in 1..=3 {
            client.look(id).await;
            client.answer(id).await;
        }
        client.cancel(cancels[0]).await;
        client.point(4).await;
        for id in &cancels[1..] {
            client.cancel(*id).await;
        }
        client.point(5).await;
        assert_eq!(
            client.said("move"),
            seen.map(|shots| json!(shots)),
            "{cancels:?}"
        );
    }
}

#[tokio::test]
async fn a_zoom_goes_beside_the_whole_picture_before_it() {
    let mut client = McpClient::new(gated_app(SCREENSHOT, picture(40)), ROOMY).await;
    client.app.release.notify_one();
    client.look(1).await;
    client.answer(1).await;
    for id in [2, 3] {
        client
            .call(id, json!({"action":"zoom","region":[0,0,10,10]}))
            .await;
        client.answer(id).await;
    }
    client.point(4).await;
    client.cancel(2).await;
    client.point(5).await;
    client.look(6).await;
    client.answer(6).await;
    client.point(7).await;
    let said = [json!([40, 44, 45]), json!([40, 45]), json!([46])];
    assert_eq!(client.said("move"), said);
}

/// The most steps a call can have, each an input that goes through.
#[tokio::test]
async fn every_step_of_the_longest_batch_goes_out() {
    let mut client = McpClient::new(gated_app(SCREENSHOT, picture(40)), ROOMY).await;
    client.app.release.notify_one();
    client.look(1).await;
    client.answer(1).await;
    let step = json!({"action":"left_click","coordinate":[1,1]});
    let mut batch = step.clone();
    batch["screenshot"] = json!(false);
    batch["then"] = json!(vec![step; 20]);
    client.call(2, batch).await;
    client.answer(2).await;
    client.click(3).await;
    client.answer(3).await;
    let mut said = vec![json!([]); 22];
    said[0] = json!([40]);
    assert_eq!(client.said("click"), said);
    client.look(4).await;
    client.answer(4).await;
    client.point(5).await;
    assert_eq!(client.said("move"), [json!([44])]);
}

#[tokio::test]
async fn a_call_keeps_the_picture_it_was_made_with_while_others_take_new_ones() {
    let mut client = McpClient::new(gated_app(SCREENSHOT, picture(49)), ROOMY).await;
    client.app.release.notify_one();
    client.look(1).await;
    client.answer(1).await;
    client
        .call(
            2,
            json!({"action":"wait","duration":0.3,"screenshot":false,
            "then":[{"action":"left_click","coordinate":[1,1]},
                {"action":"left_click","coordinate":[1,1]}]}),
        )
        .await;
    client.look(3).await;
    client.answer(3).await;
    client.point(4).await;
    assert_eq!(client.said("move"), [json!([44])]);
    client.answer(2).await;
    // What the first click changed, the old picture no longer shows.
    assert_eq!(client.said("click"), [json!([49]), json!([])]);
    client.point(5).await;
    assert_eq!(client.said("move")[1], json!([44]));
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
    assert_eq!(client.said("click"), [json!([]), json!([])]);
    client.click(3).await;
    client.answer(3).await;
    assert_eq!(client.said("click")[2], json!([46]));
}
