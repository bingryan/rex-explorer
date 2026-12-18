use rex_explorer_plugin_runtime::RuntimeError;
use rex_explorer_plugin_runtime::rpc::{CloseReason, RpcConnection, RpcOptions};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};

struct Peer {
    reader: BufReader<DuplexStream>,
    writer: DuplexStream,
}

impl Peer {
    async fn read_value(&mut self) -> Value {
        let mut line = String::new();
        let n = self.reader.read_line(&mut line).await.unwrap();
        assert!(n > 0, "peer hit EOF while waiting for a host line");
        assert!(
            line.ends_with('\n'),
            "line not newline-terminated: {line:?}"
        );
        serde_json::from_str(&line).unwrap()
    }

    async fn read_raw_line(&mut self) -> String {
        let mut line = String::new();
        let n = self.reader.read_line(&mut line).await.unwrap();
        assert!(n > 0, "peer hit EOF");
        line
    }

    async fn write_line(&mut self, line: &str) {
        self.writer.write_all(line.as_bytes()).await.unwrap();
        self.writer.write_all(b"\n").await.unwrap();
        self.writer.flush().await.unwrap();
    }

    async fn write_value(&mut self, value: &Value) {
        let line = serde_json::to_string(value).unwrap();
        self.write_line(&line).await;
    }

    async fn write_raw(&mut self, bytes: &[u8]) {
        self.writer.write_all(bytes).await.unwrap();
        self.writer.flush().await.unwrap();
    }
}

fn connect(options: RpcOptions) -> (RpcConnection, Peer) {
    let (host_in, plugin_out) = tokio::io::duplex(256 * 1024);
    let (plugin_in, host_out) = tokio::io::duplex(256 * 1024);
    let rpc = RpcConnection::new(host_in, host_out, options);
    let peer = Peer {
        reader: BufReader::new(plugin_in),
        writer: plugin_out,
    };
    (rpc, peer)
}

#[tokio::test]
async fn malformed_line_skipped_valid_response_still_correlates() {
    let (rpc, mut peer) = connect(RpcOptions::default());
    let task = tokio::spawn({
        let rpc = rpc.clone();
        async move { rpc.request("plugin.get_info", json!({})).await }
    });

    let request = peer.read_value().await;
    assert_eq!(request["method"], "plugin.get_info");
    let id = request["id"].as_u64().unwrap();

    peer.write_line("this is definitely not json").await;
    peer.write_value(&json!({"jsonrpc": "2.0", "id": id, "result": {"ok": true}}))
        .await;

    let result = task.await.unwrap().unwrap();
    assert_eq!(result, json!({"ok": true}));
    assert_eq!(rpc.strikes(), 1);
    assert!(rpc.close_reason().is_none());
}

#[tokio::test]
async fn huge_line_over_cap_dropped_and_connection_recovers() {
    let options = RpcOptions {
        max_message_bytes: 256,
        ..RpcOptions::default()
    };
    let (rpc, mut peer) = connect(options);
    let task = tokio::spawn({
        let rpc = rpc.clone();
        async move { rpc.request("plugin.get_info", json!({})).await }
    });

    let request = peer.read_value().await;
    let id = request["id"].as_u64().unwrap();

    let huge = vec![b'x'; 10_000];
    peer.write_raw(&huge).await;
    peer.write_raw(b"\n").await;
    peer.write_value(&json!({"jsonrpc": "2.0", "id": id, "result": {"recovered": true}}))
        .await;

    let result = task.await.unwrap().unwrap();
    assert_eq!(result, json!({"recovered": true}));
    assert_eq!(rpc.strikes(), 1);
    assert!(rpc.close_reason().is_none());
}

#[tokio::test]
async fn three_strikes_close_connection_and_fail_pending() {
    let options = RpcOptions {
        max_strikes: 3,
        ..RpcOptions::default()
    };
    let (rpc, mut peer) = connect(options);
    let task = tokio::spawn({
        let rpc = rpc.clone();
        async move { rpc.request("plugin.get_info", json!({})).await }
    });

    let _request = peer.read_value().await;
    peer.write_line("garbage one").await;
    peer.write_line("garbage two").await;
    peer.write_line("garbage three").await;

    let err = task.await.unwrap().unwrap_err();
    assert!(matches!(err, RuntimeError::TooManyStrikes), "got {err:?}");
    assert_eq!(rpc.close_reason(), Some(CloseReason::TooManyStrikes));
    assert_eq!(rpc.strikes(), 3);
}

#[tokio::test]
async fn partial_line_then_eof_fails_pending_closed() {
    let (rpc, mut peer) = connect(RpcOptions::default());
    let task = tokio::spawn({
        let rpc = rpc.clone();
        async move { rpc.request("plugin.get_info", json!({})).await }
    });

    let _request = peer.read_value().await;
    peer.write_raw(b"{\"jsonrpc\":\"2.0\"").await;
    drop(peer);

    let err = task.await.unwrap().unwrap_err();
    assert!(matches!(err, RuntimeError::Closed), "got {err:?}");
    assert_eq!(rpc.close_reason(), Some(CloseReason::Eof));
}

#[tokio::test(start_paused = true)]
async fn timeout_returns_error_and_late_response_ignored() {
    let (rpc, mut peer) = connect(RpcOptions::default());
    let (gate_tx, gate_rx) = tokio::sync::oneshot::channel::<()>();
    let peer_task = tokio::spawn(async move {
        let first = peer.read_value().await;
        let first_id = first["id"].as_u64().unwrap();
        let _ = gate_rx.await;
        peer.write_value(&json!({"jsonrpc": "2.0", "id": first_id, "result": "late"}))
            .await;

        let second = peer.read_value().await;
        let second_id = second["id"].as_u64().unwrap();
        peer.write_value(&json!({"jsonrpc": "2.0", "id": second_id, "result": "second"}))
            .await;
        peer
    });

    let err = rpc
        .request_with_timeout("slow.method", json!({}), Duration::from_millis(100))
        .await
        .unwrap_err();
    match err {
        RuntimeError::Timeout(method) => assert_eq!(method, "slow.method"),
        other => panic!("expected Timeout, got {other:?}"),
    }

    gate_tx.send(()).unwrap();
    let result = rpc.request("fast.method", json!({})).await.unwrap();
    assert_eq!(result, json!("second"));
    let _peer = peer_task.await.unwrap();

    assert_eq!(rpc.strikes(), 0);
    assert!(rpc.close_reason().is_none());
}

#[tokio::test]
async fn out_of_order_and_unknown_response_ids() {
    let (rpc, mut peer) = connect(RpcOptions::default());
    let first = tokio::spawn({
        let rpc = rpc.clone();
        async move { rpc.request("m.one", json!({})).await }
    });
    let second = tokio::spawn({
        let rpc = rpc.clone();
        async move { rpc.request("m.two", json!({})).await }
    });

    let mut id_one = None;
    let mut id_two = None;
    for _ in 0..2 {
        let value = peer.read_value().await;
        let id = value["id"].as_u64().unwrap();
        match value["method"].as_str().unwrap() {
            "m.one" => id_one = Some(id),
            "m.two" => id_two = Some(id),
            other => panic!("unexpected method {other}"),
        }
    }
    let id_one = id_one.unwrap();
    let id_two = id_two.unwrap();
    assert_ne!(id_one, id_two);

    peer.write_value(&json!({"jsonrpc": "2.0", "id": 999_999, "result": "unknown"}))
        .await;
    peer.write_value(&json!({"jsonrpc": "2.0", "id": id_two, "result": "two"}))
        .await;
    peer.write_value(&json!({"jsonrpc": "2.0", "id": id_one, "result": "one"}))
        .await;
    // Duplicate response for an already-resolved id must be ignored.
    peer.write_value(&json!({"jsonrpc": "2.0", "id": id_one, "result": "duplicate"}))
        .await;
    peer.write_value(&json!({"jsonrpc": "2.0", "id": id_two, "result": "duplicate"}))
        .await;

    assert_eq!(first.await.unwrap().unwrap(), json!("one"));
    assert_eq!(second.await.unwrap().unwrap(), json!("two"));

    // Connection remains healthy after unknown/duplicate responses.
    let third = tokio::spawn({
        let rpc = rpc.clone();
        async move { rpc.request("m.three", json!({})).await }
    });
    let req = peer.read_value().await;
    let id_three = req["id"].as_u64().unwrap();
    peer.write_value(&json!({"jsonrpc": "2.0", "id": id_three, "result": "three"}))
        .await;
    assert_eq!(third.await.unwrap().unwrap(), json!("three"));
    assert_eq!(rpc.strikes(), 0);
}

#[tokio::test]
async fn notification_delivered_no_id() {
    let (rpc, mut peer) = connect(RpcOptions::default());
    let mut notifications = rpc.subscribe_notifications();

    rpc.notify(
        "event",
        json!({"event": "project.opened", "data": {"project_id": "p1"}}),
    )
    .unwrap();
    let sent = peer.read_value().await;
    assert!(sent.get("id").is_none(), "notification must not carry id");
    assert_eq!(sent["method"], "event");

    peer.write_value(
        &json!({"jsonrpc": "2.0", "method": "event", "params": {"event": "project.opened"}}),
    )
    .await;

    let received = tokio::time::timeout(Duration::from_secs(1), notifications.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(received.method, "event");
    assert_eq!(received.params, Some(json!({"event": "project.opened"})));
    assert_eq!(rpc.strikes(), 0);
}

#[tokio::test]
async fn plugin_to_host_request_gets_method_not_found() {
    let (rpc, mut peer) = connect(RpcOptions::default());

    peer.write_value(&json!({
        "jsonrpc": "2.0",
        "id": "plugin-generated-id",
        "method": "host.do_something",
        "params": {}
    }))
    .await;

    let reply = peer.read_value().await;
    assert_eq!(reply["jsonrpc"], "2.0");
    assert_eq!(reply["id"], json!("plugin-generated-id"));
    assert_eq!(reply["error"]["code"], -32601);
    assert!(reply.get("result").is_none());
    assert_eq!(rpc.strikes(), 0);
    assert!(rpc.close_reason().is_none());
}

#[tokio::test]
async fn request_serializes_single_line_without_embedded_newlines() {
    let (rpc, mut peer) = connect(RpcOptions::default());
    let payload = json!({"text": "line1\nline2\r\nline3", "nested": {"v": "a\nb"}});
    let task = tokio::spawn({
        let rpc = rpc.clone();
        let payload = payload.clone();
        async move { rpc.request("m.embed", payload).await }
    });

    let raw = peer.read_raw_line().await;
    assert_eq!(raw.matches('\n').count(), 1, "raw line: {raw:?}");
    assert!(raw.ends_with('\n'));
    let value: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(value["method"], "m.embed");
    assert_eq!(value["params"], payload);
    let id = value["id"].as_u64().unwrap();
    peer.write_value(&json!({"jsonrpc": "2.0", "id": id, "result": null}))
        .await;
    task.await.unwrap().unwrap();

    rpc.notify("note", json!({"text": "x\ny"})).unwrap();
    let raw = peer.read_raw_line().await;
    assert_eq!(raw.matches('\n').count(), 1, "raw line: {raw:?}");
    let value: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(value["params"]["text"], "x\ny");
    assert!(value.get("id").is_none());
}

#[tokio::test]
async fn host_close_fails_pending_and_sets_closed_watch() {
    let (rpc, mut peer) = connect(RpcOptions::default());
    let mut closed = rpc.subscribe_closed();
    let task = tokio::spawn({
        let rpc = rpc.clone();
        async move { rpc.request("slow.method", json!({})).await }
    });

    let _request = peer.read_value().await;
    rpc.close();

    let err = task.await.unwrap().unwrap_err();
    assert!(matches!(err, RuntimeError::Closed), "got {err:?}");
    assert_eq!(rpc.close_reason(), Some(CloseReason::ClosedByHost));
    closed.wait_for(|reason| reason.is_some()).await.unwrap();
    assert_eq!(*closed.borrow(), Some(CloseReason::ClosedByHost));
}

#[tokio::test]
async fn remote_error_response_maps_to_rpc_error() {
    let (rpc, mut peer) = connect(RpcOptions::default());
    let task = tokio::spawn({
        let rpc = rpc.clone();
        async move { rpc.request("project.get", json!({})).await }
    });
    let request = peer.read_value().await;
    let id = request["id"].as_u64().unwrap();
    peer.write_value(&json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {"code": -32602, "message": "invalid params"}
    }))
    .await;

    let err = task.await.unwrap().unwrap_err();
    match err {
        RuntimeError::Rpc(message) => {
            assert!(message.contains("-32602"), "message: {message}");
            assert!(message.contains("invalid params"), "message: {message}");
        }
        other => panic!("expected Rpc error, got {other:?}"),
    }
    assert_eq!(rpc.strikes(), 0);
}

#[tokio::test]
async fn stuck_writer_times_out_and_close_recovers_without_blocking() {
    // Tiny duplex buffers; plugin side never reads stdin so writer_task blocks mid-write.
    let (host_in, _plugin_out) = tokio::io::duplex(16);
    let (plugin_in, host_out) = tokio::io::duplex(16);
    let rpc = RpcConnection::new(host_in, host_out, RpcOptions::default());

    let big = "x".repeat(65536);
    let err = rpc
        .request_with_timeout("big", json!({"blob": big}), Duration::from_millis(80))
        .await
        .unwrap_err();
    assert!(matches!(err, RuntimeError::Timeout(_)), "got {err:?}");

    // Outgoing queue is bounded: notify must report backpressure instead of growing forever.
    let mut saw_full = false;
    for _ in 0..300 {
        match rpc.notify("event", json!({"n": 1})) {
            Ok(()) => {}
            Err(RuntimeError::Rpc(message)) if message.contains("outgoing queue full") => {
                saw_full = true;
                break;
            }
            Err(other) => panic!("unexpected notify error: {other:?}"),
        }
    }
    assert!(
        saw_full,
        "notify must eventually report a full outgoing queue"
    );

    rpc.close();
    assert_eq!(rpc.close_reason(), Some(CloseReason::ClosedByHost));
    assert!(matches!(
        rpc.notify("event", json!({})),
        Err(RuntimeError::Closed)
    ));
    assert!(matches!(
        rpc.request_with_timeout("x", json!({}), Duration::from_millis(80))
            .await,
        Err(RuntimeError::Closed)
    ));
    drop(plugin_in);
}
