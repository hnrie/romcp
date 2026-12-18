mod common;

use common::romcp_command;
use std::net::SocketAddr;
#[cfg(unix)]
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use reqwest::{Client, Response, StatusCode};
use romcp::server::RomcpServer;
use romcp::transport::socket;
use romcp::transport::{TransportConfig, TransportMode, serve_http_listener};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
#[cfg(unix)]
use tokio::net::UnixStream;
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep, timeout};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);

// =============================================================================
// Shared Helpers
// =============================================================================

fn http_client() -> Client {
    Client::builder()
        .no_proxy() // This client talks only to the loopback test listener.
        .timeout(REQUEST_TIMEOUT)
        .build()
        .expect("build reqwest client")
}

async fn spawn_http_server(
    mut config: TransportConfig,
) -> (
    SocketAddr,
    CancellationToken,
    JoinHandle<anyhow::Result<()>>,
) {
    let server = RomcpServer::new().expect("create RomcpServer");
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral 127.0.0.1:0");
    let addr = listener.local_addr().expect("listener local_addr");
    config.bind = addr;

    let ct = CancellationToken::new();
    let task_ct = ct.clone();
    let handle =
        tokio::spawn(async move { serve_http_listener(server, listener, &config, task_ct).await });

    (addr, ct, handle)
}

async fn shutdown_server(ct: CancellationToken, handle: JoinHandle<anyhow::Result<()>>) {
    ct.cancel();
    let join_res = timeout(SHUTDOWN_TIMEOUT, handle)
        .await
        .expect("server task timed out during shutdown")
        .expect("server task panicked");
    join_res.expect("server task returned error");
}

fn initialize_payload(id: u64, protocol_version: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "initialize",
        "params": {
            "protocolVersion": protocol_version,
            "capabilities": {},
            "clientInfo": {
                "name": "romcp-transports-live-test",
                "version": env!("CARGO_PKG_VERSION"),
            }
        }
    })
}

fn initialized_notification() -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "notifications/initialized"
    })
}

fn tools_list_payload(id: u64) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/list",
        "params": {}
    })
}

fn tools_call_payload(id: u64, name: &str, arguments: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/call",
        "params": {
            "name": name,
            "arguments": arguments
        }
    })
}

fn resources_read_payload(id: u64, uri: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "resources/read",
        "params": {
            "uri": uri
        }
    })
}

fn assert_jsonrpc_ok(resp: &Value, expected_id: u64, label: &str) -> Value {
    assert_eq!(
        resp.get("jsonrpc").and_then(Value::as_str),
        Some("2.0"),
        "{label}: response missing jsonrpc=2.0: {resp}"
    );
    assert_eq!(
        resp.get("id").and_then(Value::as_u64),
        Some(expected_id),
        "{label}: unexpected response id: {resp}"
    );
    assert!(
        resp.get("error").is_none(),
        "{label}: unexpected JSON-RPC error: {resp}"
    );
    resp.get("result")
        .cloned()
        .unwrap_or_else(|| panic!("{label}: response missing result: {resp}"))
}

fn extract_tool_json(resp: &Value, expected_id: u64, tool_name: &str) -> Value {
    let result = assert_jsonrpc_ok(resp, expected_id, tool_name);
    assert_ne!(
        result.get("isError").and_then(Value::as_bool),
        Some(true),
        "tool '{tool_name}' returned isError=true: {result}"
    );
    if let Some(structured) = result.get("structuredContent") {
        assert!(
            structured.is_object(),
            "tool '{tool_name}' structuredContent should be an object: {structured}"
        );
        return structured.clone();
    }
    let text = result
        .get("content")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(|item| item.get("text"))
        .and_then(Value::as_str)
        .unwrap_or_else(|| {
            panic!(
                "tool '{tool_name}' returned neither structuredContent nor text content: {result}"
            )
        });
    serde_json::from_str(text)
        .unwrap_or_else(|e| panic!("tool '{tool_name}' text was not valid JSON ({e}): {text}"))
}

/// Parses a Streamable HTTP response body that may be either `application/json`
/// or `text/event-stream` (SSE framing with `data:` lines).
async fn parse_streamable_http_response(
    resp: Response,
) -> (StatusCode, reqwest::header::HeaderMap, Value) {
    let status = resp.status();
    let headers = resp.headers().clone();
    let content_type = headers
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_ascii_lowercase();

    let body = timeout(REQUEST_TIMEOUT, resp.text())
        .await
        .expect("timed out reading Streamable HTTP response body")
        .expect("read Streamable HTTP response body");

    if content_type.contains("text/event-stream") {
        let normalized = body.replace("\r\n", "\n");
        let mut parsed_messages = Vec::new();
        for block in normalized.split("\n\n") {
            let mut data_lines = Vec::new();
            for line in block.lines() {
                if line.starts_with(':') {
                    continue;
                }
                if let Some(rest) = line.strip_prefix("data:") {
                    data_lines.push(rest.strip_prefix(' ').unwrap_or(rest));
                }
            }
            if data_lines.is_empty() {
                continue;
            }
            let payload = data_lines.join("\n");
            let trimmed = payload.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                parsed_messages.push(val);
            }
        }

        let json_msg = parsed_messages
            .into_iter()
            .find(|v| v.get("result").is_some() || v.get("error").is_some())
            .unwrap_or_else(|| {
                panic!("no JSON-RPC response message found in SSE body (status={status}):\n{body}")
            });

        (status, headers, json_msg)
    } else {
        let json_msg: Value = serde_json::from_str(&body).unwrap_or_else(|e| {
            panic!(
                "expected JSON body for content-type '{content_type}' (status={status}), error={e}:\n{body}"
            )
        });
        (status, headers, json_msg)
    }
}

/// Incremental SSE event reader backed by `reqwest::Response::chunk()`.
struct SseEvent {
    event: Option<String>,
    data: String,
}

struct SseStreamReader {
    resp: Response,
    buf: String,
}

impl SseStreamReader {
    fn new(resp: Response) -> Self {
        Self {
            resp,
            buf: String::new(),
        }
    }

    async fn next_event(&mut self) -> SseEvent {
        let deadline = Instant::now() + REQUEST_TIMEOUT;
        loop {
            if let Some(evt) = self.try_pop_event() {
                return evt;
            }

            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "timed out waiting for next SSE event; buffered so far: {:?}",
                self.buf
            );

            let chunk = timeout(remaining, self.resp.chunk())
                .await
                .expect("timed out reading SSE chunk")
                .expect("error reading SSE chunk")
                .expect("SSE stream ended unexpectedly before receiving expected event");

            let text = String::from_utf8(chunk.to_vec())
                .expect("SSE chunk should be valid UTF-8")
                .replace("\r\n", "\n");
            self.buf.push_str(&text);
        }
    }

    fn try_pop_event(&mut self) -> Option<SseEvent> {
        loop {
            let idx = self.buf.find("\n\n")?;
            let block: String = self.buf.drain(..idx + 2).collect();
            let block = block.trim_end_matches('\n');

            let mut event_name: Option<String> = None;
            let mut data_lines: Vec<String> = Vec::new();

            for line in block.lines() {
                if line.starts_with(':') || line.is_empty() {
                    continue;
                }
                if let Some(rest) = line.strip_prefix("event:") {
                    event_name = Some(rest.strip_prefix(' ').unwrap_or(rest).to_string());
                } else if let Some(rest) = line.strip_prefix("data:") {
                    data_lines.push(rest.strip_prefix(' ').unwrap_or(rest).to_string());
                }
            }

            if event_name.is_none() && data_lines.is_empty() {
                continue;
            }

            return Some(SseEvent {
                event: event_name,
                data: data_lines.join("\n"),
            });
        }
    }

    async fn next_message_for_id(&mut self, expected_id: u64) -> Value {
        loop {
            let evt = self.next_event().await;
            if evt.event.as_deref() != Some("message") {
                continue;
            }
            let val: Value = serde_json::from_str(&evt.data).unwrap_or_else(|e| {
                panic!("invalid JSON in SSE message event ({e}): {}", evt.data)
            });
            if val.get("id").and_then(Value::as_u64) == Some(expected_id) {
                return val;
            }
        }
    }
}

/// Generic newline-delimited JSON-RPC client for TCP and Unix domain socket transports.
struct NdjsonClient<R, W> {
    reader: BufReader<R>,
    writer: W,
}

impl<R: AsyncRead + Unpin, W: AsyncWrite + Unpin> NdjsonClient<R, W> {
    fn new(reader: R, writer: W) -> Self {
        Self {
            reader: BufReader::new(reader),
            writer,
        }
    }

    async fn send(&mut self, msg: &Value) {
        let raw = serde_json::to_string(msg).expect("serialize JSON-RPC message");
        assert!(!raw.contains('\n'), "NDJSON message must be single-line");
        self.writer
            .write_all(raw.as_bytes())
            .await
            .expect("write NDJSON message");
        self.writer
            .write_all(b"\n")
            .await
            .expect("write NDJSON newline");
        self.writer.flush().await.expect("flush NDJSON stream");
    }

    async fn request(&mut self, payload: &Value, expected_id: u64) -> Value {
        self.send(payload).await;
        let mut line = String::new();
        loop {
            line.clear();
            let n = timeout(REQUEST_TIMEOUT, self.reader.read_line(&mut line))
                .await
                .expect("timed out reading NDJSON response")
                .expect("read NDJSON line");
            assert!(n > 0, "NDJSON stream closed unexpectedly (EOF)");

            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let val: Value = serde_json::from_str(trimmed)
                .unwrap_or_else(|e| panic!("invalid JSON on NDJSON stream ({e}): {trimmed:?}"));
            assert_eq!(
                val.get("jsonrpc").and_then(Value::as_str),
                Some("2.0"),
                "expected JSON-RPC 2.0 frame: {val}"
            );
            if val.get("id").and_then(Value::as_u64) == Some(expected_id) {
                return val;
            }
        }
    }
}

async fn ws_request<S, R>(sink: &mut S, stream: &mut R, payload: &Value, expected_id: u64) -> Value
where
    S: futures::Sink<WsMessage, Error = tokio_tungstenite::tungstenite::Error> + Unpin,
    R: futures::Stream<Item = Result<WsMessage, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    let text = serde_json::to_string(payload).expect("serialize WS JSON-RPC");
    sink.send(WsMessage::text(text))
        .await
        .expect("send WS text frame");

    loop {
        let frame = timeout(REQUEST_TIMEOUT, stream.next())
            .await
            .expect("timed out waiting for WS response frame")
            .expect("WS stream ended unexpectedly")
            .expect("WS receive error");

        match frame {
            WsMessage::Text(txt) => {
                let val: Value = serde_json::from_str(&txt)
                    .unwrap_or_else(|e| panic!("invalid JSON in WS text frame ({e}): {txt}"));
                assert_eq!(val.get("jsonrpc").and_then(Value::as_str), Some("2.0"));
                if val.get("id").and_then(Value::as_u64) == Some(expected_id) {
                    return val;
                }
            }
            WsMessage::Ping(p) => {
                sink.send(WsMessage::Pong(p)).await.expect("send WS pong");
            }
            WsMessage::Pong(_) => {}
            other => panic!("unexpected WS frame while awaiting id {expected_id}: {other:?}"),
        }
    }
}

// =============================================================================
// 1. Streamable HTTP (Stateful)
// =============================================================================

#[tokio::test]
#[ignore = "requires live Roblox documentation services"]
async fn streamable_http_stateful_live() {
    let config = TransportConfig {
        mode: TransportMode::StreamableHttp,
        stateless: false,
        json_response: false,
        ..TransportConfig::default()
    };
    let (addr, ct, handle) = spawn_http_server(config).await;
    let client = http_client();
    let base = format!("http://{addr}");

    // GET /health
    let health: Value = client
        .get(format!("{base}/health"))
        .send()
        .await
        .expect("GET /health")
        .error_for_status()
        .expect("/health status 200")
        .json()
        .await
        .expect("parse /health JSON");
    assert_eq!(health["status"].as_str(), Some("ok"));
    assert_eq!(health["mode"].as_str(), Some("streamable-http"));
    assert_eq!(
        health["endpoints"]["streamable_http"].as_str(),
        Some("/mcp")
    );

    // POST /mcp initialize
    let init_resp = client
        .post(format!("{base}/mcp"))
        .header("Accept", "application/json, text/event-stream")
        .header("Content-Type", "application/json")
        .json(&initialize_payload(1, "2025-03-26"))
        .send()
        .await
        .expect("POST /mcp initialize");
    let (init_status, init_headers, init_json) = parse_streamable_http_response(init_resp).await;
    assert_eq!(init_status, StatusCode::OK);

    let session_id = init_headers
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
        .expect("Mcp-Session-Id response header must be present in stateful mode");
    assert!(!session_id.is_empty(), "Mcp-Session-Id must be non-empty");

    let init_result = assert_jsonrpc_ok(&init_json, 1, "streamable_http initialize");
    assert_eq!(init_result["serverInfo"]["name"].as_str(), Some("romcp"));

    // POST /mcp notifications/initialized -> 202 Accepted
    let notif_resp = client
        .post(format!("{base}/mcp"))
        .header("Accept", "application/json, text/event-stream")
        .header("Content-Type", "application/json")
        .header("Mcp-Session-Id", &session_id)
        .json(&initialized_notification())
        .send()
        .await
        .expect("POST /mcp notifications/initialized");
    assert_eq!(notif_resp.status(), StatusCode::ACCEPTED);

    // POST /mcp tools/list -> 15 tools
    let list_resp = client
        .post(format!("{base}/mcp"))
        .header("Accept", "application/json, text/event-stream")
        .header("Content-Type", "application/json")
        .header("Mcp-Session-Id", &session_id)
        .json(&tools_list_payload(2))
        .send()
        .await
        .expect("POST /mcp tools/list");
    let (list_status, _, list_json) = parse_streamable_http_response(list_resp).await;
    assert_eq!(list_status, StatusCode::OK);
    let list_result = assert_jsonrpc_ok(&list_json, 2, "streamable_http tools/list");
    let tools = list_result["tools"].as_array().expect("tools array");
    assert_eq!(tools.len(), 15, "expected 15 tools, got {}", tools.len());

    // POST /mcp tools/call ref_stats -> live classes_present > 500
    let stats_resp = client
        .post(format!("{base}/mcp"))
        .header("Accept", "application/json, text/event-stream")
        .header("Content-Type", "application/json")
        .header("Mcp-Session-Id", &session_id)
        .json(&tools_call_payload(3, "ref_stats", json!({})))
        .send()
        .await
        .expect("POST /mcp ref_stats");
    let (stats_status, _, stats_json) = parse_streamable_http_response(stats_resp).await;
    assert_eq!(stats_status, StatusCode::OK);
    let stats = extract_tool_json(&stats_json, 3, "ref_stats");
    assert!(
        stats["classes_present"].as_u64().unwrap_or(0) > 500,
        "expected classes_present > 500, got: {stats}"
    );

    // DELETE /mcp -> 2xx
    let del_resp = client
        .delete(format!("{base}/mcp"))
        .header("Mcp-Session-Id", &session_id)
        .send()
        .await
        .expect("DELETE /mcp");
    assert!(
        del_resp.status().is_success(),
        "expected 2xx from DELETE /mcp, got {}",
        del_resp.status()
    );

    // Subsequent POST /mcp with closed session ID -> rejected (404 / 401 / 400)
    let after_del_resp = client
        .post(format!("{base}/mcp"))
        .header("Accept", "application/json, text/event-stream")
        .header("Content-Type", "application/json")
        .header("Mcp-Session-Id", &session_id)
        .json(&tools_list_payload(4))
        .send()
        .await
        .expect("POST /mcp after DELETE");
    let rejected_status = after_del_resp.status().as_u16();
    assert!(
        matches!(rejected_status, 400 | 401 | 404),
        "expected closed session to be rejected with 400/401/404, got {rejected_status}"
    );

    shutdown_server(ct, handle).await;
}

// =============================================================================
// 2. Streamable HTTP (Stateless + JSON Response)
// =============================================================================

fn assert_stateless_json_headers(headers: &reqwest::header::HeaderMap) {
    let content_type = headers
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    assert_eq!(
        content_type.split(';').next().map(str::trim),
        Some("application/json"),
        "unexpected stateless Content-Type: {content_type}"
    );
    assert!(
        !headers.contains_key("Mcp-Session-Id"),
        "stateless responses must not assign an MCP session ID"
    );
}

#[tokio::test]
#[ignore = "requires live Roblox documentation services"]
async fn streamable_http_stateless_json_live() {
    let config = TransportConfig {
        mode: TransportMode::StreamableHttp,
        stateless: true,
        json_response: true,
        ..TransportConfig::default()
    };
    let (addr, ct, handle) = spawn_http_server(config).await;
    let client = http_client();
    let mcp_url = format!("http://{addr}/mcp");

    // initialize (no Mcp-Session-Id)
    let init_resp = client
        .post(&mcp_url)
        .header("Accept", "application/json, text/event-stream")
        .header("Content-Type", "application/json")
        .json(&initialize_payload(1, "2025-03-26"))
        .send()
        .await
        .expect("POST /mcp stateless initialize");
    let (status, headers, init_json) = parse_streamable_http_response(init_resp).await;
    assert_eq!(status, StatusCode::OK);
    assert_stateless_json_headers(&headers);
    let init_result = assert_jsonrpc_ok(&init_json, 1, "stateless initialize");
    assert_eq!(init_result["serverInfo"]["name"].as_str(), Some("romcp"));

    // tools/list (no Mcp-Session-Id)
    let list_resp = client
        .post(&mcp_url)
        .header("Accept", "application/json, text/event-stream")
        .header("Content-Type", "application/json")
        .json(&tools_list_payload(2))
        .send()
        .await
        .expect("POST /mcp stateless tools/list");
    let (status, headers, list_json) = parse_streamable_http_response(list_resp).await;
    assert_eq!(status, StatusCode::OK);
    assert_stateless_json_headers(&headers);
    let list_result = assert_jsonrpc_ok(&list_json, 2, "stateless tools/list");
    let tools = list_result["tools"].as_array().expect("tools array");
    assert_eq!(tools.len(), 15);
    for expected_tool in ["docs_latest_features", "ref_get_class"] {
        assert!(
            tools.iter().any(|tool| tool["name"] == expected_tool),
            "stateless tool list missing {expected_tool}: {tools:?}"
        );
    }

    // tools/call docs_latest_features (no Mcp-Session-Id)
    let feat_resp = client
        .post(&mcp_url)
        .header("Accept", "application/json, text/event-stream")
        .header("Content-Type", "application/json")
        .json(&tools_call_payload(3, "docs_latest_features", json!({})))
        .send()
        .await
        .expect("POST /mcp stateless docs_latest_features");
    let (status, headers, feat_json) = parse_streamable_http_response(feat_resp).await;
    assert_eq!(status, StatusCode::OK);
    assert_stateless_json_headers(&headers);
    let features = extract_tool_json(&feat_json, 3, "docs_latest_features");
    let entries = features["features"]
        .as_array()
        .expect("live Roblox features array");
    assert!(
        !entries.is_empty(),
        "expected non-empty live Roblox features array: {features}"
    );
    assert!(
        entries.iter().all(|entry| {
            entry["name"]
                .as_str()
                .is_some_and(|name| !name.trim().is_empty())
        }),
        "expected named entries from the Roblox features feed: {features}"
    );
    assert_eq!(features["total_features"], json!(entries.len()));
    assert_eq!(features["matched_features"], json!(entries.len()));

    shutdown_server(ct, handle).await;
}

// =============================================================================
// 3. Legacy HTTP+SSE (MCP 2024-11-05)
// =============================================================================

#[tokio::test]
#[ignore = "requires live Roblox documentation services"]
async fn legacy_http_sse_live() {
    let config = TransportConfig {
        mode: TransportMode::Sse,
        ..TransportConfig::default()
    };
    let (addr, ct, handle) = spawn_http_server(config).await;
    let client = http_client();
    let base = format!("http://{addr}");

    // Open streaming GET /sse
    let sse_resp = client
        .get(format!("{base}/sse"))
        .header("Accept", "text/event-stream")
        .send()
        .await
        .expect("GET /sse");
    assert_eq!(sse_resp.status(), StatusCode::OK);
    let sse_ct = sse_resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    assert!(
        sse_ct.contains("text/event-stream"),
        "expected text/event-stream on GET /sse, got: {sse_ct}"
    );

    let mut sse = SseStreamReader::new(sse_resp);

    // First SSE event must be `event: endpoint` with `/message?sessionId=<uuid>`
    let first = sse.next_event().await;
    assert_eq!(
        first.event.as_deref(),
        Some("endpoint"),
        "first SSE event must be 'endpoint', got: {:?} (data={:?})",
        first.event,
        first.data
    );
    assert!(
        first.data.starts_with("/message?sessionId="),
        "unexpected endpoint URI: {}",
        first.data
    );
    let advertised_session_id = first.data.trim_start_matches("/message?sessionId=").trim();
    assert!(
        Uuid::parse_str(advertised_session_id).is_ok(),
        "endpoint sessionId should be a valid UUID, got: {advertised_session_id}"
    );
    let post_url = format!("{base}{}", first.data);

    // Negative test: missing sessionId -> 400
    let missing_sid = client
        .post(format!("{base}/message"))
        .json(&tools_list_payload(99))
        .send()
        .await
        .expect("POST /message without sessionId");
    assert_eq!(missing_sid.status(), StatusCode::BAD_REQUEST);

    // Negative test: unknown sessionId -> 404
    let unknown_sid = client
        .post(format!(
            "{base}/message?sessionId=00000000-0000-0000-0000-000000000000"
        ))
        .json(&tools_list_payload(100))
        .send()
        .await
        .expect("POST /message with unknown sessionId");
    assert_eq!(unknown_sid.status(), StatusCode::NOT_FOUND);

    // POST initialize -> 202, read response from SSE stream
    let r = client
        .post(&post_url)
        .json(&initialize_payload(1, "2024-11-05"))
        .send()
        .await
        .expect("POST initialize");
    assert_eq!(r.status(), StatusCode::ACCEPTED);
    let init_msg = sse.next_message_for_id(1).await;
    let init_res = assert_jsonrpc_ok(&init_msg, 1, "sse initialize");
    assert_eq!(init_res["serverInfo"]["name"].as_str(), Some("romcp"));

    // POST notifications/initialized -> 202
    let r = client
        .post(&post_url)
        .json(&initialized_notification())
        .send()
        .await
        .expect("POST notifications/initialized");
    assert_eq!(r.status(), StatusCode::ACCEPTED);

    // POST tools/list -> 202, read response from SSE stream
    let r = client
        .post(&post_url)
        .json(&tools_list_payload(2))
        .send()
        .await
        .expect("POST tools/list");
    assert_eq!(r.status(), StatusCode::ACCEPTED);
    let list_msg = sse.next_message_for_id(2).await;
    let list_res = assert_jsonrpc_ok(&list_msg, 2, "sse tools/list");
    assert_eq!(list_res["tools"].as_array().expect("tools array").len(), 15);

    // POST tools/call ref_get_enum(Material) -> 202, read response from SSE stream
    let r = client
        .post(&post_url)
        .json(&tools_call_payload(
            3,
            "ref_get_enum",
            json!({ "name": "Material" }),
        ))
        .send()
        .await
        .expect("POST ref_get_enum");
    assert_eq!(r.status(), StatusCode::ACCEPTED);
    let enum_msg = sse.next_message_for_id(3).await;
    let material = extract_tool_json(&enum_msg, 3, "ref_get_enum");
    assert_eq!(material["enum"]["name"].as_str(), Some("Material"));
    assert!(
        material["items"]
            .as_array()
            .is_some_and(|items| items.iter().any(|i| i["name"].as_str() == Some("Plastic"))),
        "Enum.Material should contain Plastic: {material}"
    );

    drop(sse);
    shutdown_server(ct, handle).await;
}

// =============================================================================
// 4. WebSocket MCP Transport
// =============================================================================

#[tokio::test]
#[ignore = "requires live Roblox documentation services"]
async fn websocket_mcp_live() {
    let config = TransportConfig {
        mode: TransportMode::Ws,
        ..TransportConfig::default()
    };
    let (addr, ct, handle) = spawn_http_server(config).await;

    let mut req = format!("ws://{addr}/ws")
        .into_client_request()
        .expect("build WS client request");
    req.headers_mut().insert(
        "Sec-WebSocket-Protocol",
        "mcp".parse().expect("valid header value"),
    );

    let (ws_stream, upgrade_resp) = timeout(REQUEST_TIMEOUT, connect_async(req))
        .await
        .expect("WS connect timed out")
        .expect("WS connect failed");

    assert_eq!(
        upgrade_resp
            .headers()
            .get("sec-websocket-protocol")
            .and_then(|v| v.to_str().ok()),
        Some("mcp"),
        "server must negotiate Sec-WebSocket-Protocol: mcp"
    );

    let (mut sink, mut stream) = ws_stream.split();

    // initialize
    let init_msg = ws_request(
        &mut sink,
        &mut stream,
        &initialize_payload(1, "2025-03-26"),
        1,
    )
    .await;
    let init_res = assert_jsonrpc_ok(&init_msg, 1, "ws initialize");
    assert_eq!(init_res["serverInfo"]["name"].as_str(), Some("romcp"));

    // notifications/initialized
    sink.send(WsMessage::text(
        serde_json::to_string(&initialized_notification()).unwrap(),
    ))
    .await
    .expect("send WS notifications/initialized");

    // tools/list
    let list_msg = ws_request(&mut sink, &mut stream, &tools_list_payload(2), 2).await;
    let list_res = assert_jsonrpc_ok(&list_msg, 2, "ws tools/list");
    assert_eq!(list_res["tools"].as_array().expect("tools array").len(), 15);

    // tools/call docs_get_page("cloud")
    let page_msg = ws_request(
        &mut sink,
        &mut stream,
        &tools_call_payload(3, "docs_get_page", json!({ "path_or_url": "cloud" })),
        3,
    )
    .await;
    let page = extract_tool_json(&page_msg, 3, "docs_get_page");
    assert_eq!(page["path"].as_str(), Some("cloud"));
    assert!(
        page["content"].as_str().is_some_and(|c| c.len() > 100),
        "docs_get_page(cloud) returned unexpectedly short content: {page}"
    );

    // resources/read roblox://ref/stats
    let res_msg = ws_request(
        &mut sink,
        &mut stream,
        &resources_read_payload(4, "roblox://ref/stats"),
        4,
    )
    .await;
    let res_result = assert_jsonrpc_ok(&res_msg, 4, "ws resources/read");
    let contents = res_result["contents"]
        .as_array()
        .expect("resources/read contents array");
    assert!(!contents.is_empty());
    assert_eq!(contents[0]["uri"].as_str(), Some("roblox://ref/stats"));
    let stats_json: Value = serde_json::from_str(
        contents[0]["text"]
            .as_str()
            .expect("roblox://ref/stats text"),
    )
    .expect("parse roblox://ref/stats JSON");
    assert!(stats_json["classes_present"].as_u64().unwrap_or(0) > 500);

    let _ = sink.send(WsMessage::Close(None)).await;
    drop(sink);
    drop(stream);
    shutdown_server(ct, handle).await;
}

// =============================================================================
// 5. Combined HTTP Mode (Streamable HTTP + Legacy SSE + WebSocket simultaneously)
// =============================================================================

#[tokio::test]
#[ignore = "requires live Roblox documentation services"]
async fn combined_http_all_transports_simultaneously_live() {
    let config = TransportConfig {
        mode: TransportMode::Http,
        ..TransportConfig::default()
    };
    let (addr, ct, handle) = spawn_http_server(config).await;
    let client = http_client();
    let base = format!("http://{addr}");

    // Verify GET /health advertises all 4 endpoints
    let health_resp = client
        .get(format!("{base}/health"))
        .header("Origin", "https://example.com")
        .send()
        .await
        .expect("GET /health");
    assert_eq!(health_resp.status(), StatusCode::OK);

    // Actual-request CORS expose-headers check
    let health_expose = health_resp
        .headers()
        .get("access-control-expose-headers")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_ascii_lowercase();
    assert!(
        health_expose.contains("mcp-session-id"),
        "expected access-control-expose-headers containing mcp-session-id on GET /health, got: {health_expose:?}"
    );

    let health: Value = health_resp.json().await.expect("parse /health JSON");
    assert_eq!(health["status"].as_str(), Some("ok"));
    assert_eq!(health["mode"].as_str(), Some("http"));
    assert_eq!(
        health["endpoints"]["streamable_http"].as_str(),
        Some("/mcp")
    );
    assert_eq!(health["endpoints"]["sse"].as_str(), Some("/sse"));
    assert_eq!(
        health["endpoints"]["sse_message"].as_str(),
        Some("/message")
    );
    assert_eq!(health["endpoints"]["websocket"].as_str(), Some("/ws"));

    // Verify CORS preflight OPTIONS /mcp
    let cors_resp = client
        .request(reqwest::Method::OPTIONS, format!("{base}/mcp"))
        .header("Origin", "https://example.com")
        .header("Access-Control-Request-Method", "POST")
        .header(
            "Access-Control-Request-Headers",
            "content-type, mcp-session-id",
        )
        .send()
        .await
        .expect("OPTIONS /mcp");
    assert!(
        cors_resp.status().is_success(),
        "OPTIONS /mcp should succeed, got {}",
        cors_resp.status()
    );
    let allow_origin = cors_resp
        .headers()
        .get("access-control-allow-origin")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    assert!(
        !allow_origin.is_empty(),
        "OPTIONS /mcp must return access-control-allow-origin"
    );
    // Preflight returns allow-headers; non-preflight (and/or preflight) exposes mcp-session-id
    let allow_headers = cors_resp
        .headers()
        .get("access-control-allow-headers")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let expose_headers = cors_resp
        .headers()
        .get("access-control-expose-headers")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_ascii_lowercase();
    assert!(
        allow_headers.contains("mcp-session-id") || expose_headers.contains("mcp-session-id"),
        "OPTIONS /mcp CORS headers should reference mcp-session-id; allow-headers={allow_headers:?}, expose-headers={expose_headers:?}"
    );

    // (A) Streamable HTTP (/mcp) on the shared server
    let init_resp = client
        .post(format!("{base}/mcp"))
        .header("Origin", "https://example.com")
        .header("Accept", "application/json, text/event-stream")
        .header("Content-Type", "application/json")
        .json(&initialize_payload(1, "2025-03-26"))
        .send()
        .await
        .expect("combined POST /mcp initialize");
    let (status, headers, init_json) = parse_streamable_http_response(init_resp).await;
    assert_eq!(status, StatusCode::OK);
    let mcp_expose = headers
        .get("access-control-expose-headers")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_ascii_lowercase();
    assert!(
        mcp_expose.contains("mcp-session-id"),
        "POST /mcp must expose mcp-session-id via access-control-expose-headers, got: {mcp_expose:?}"
    );
    let session_id = headers
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .expect("combined /mcp Mcp-Session-Id")
        .to_string();
    assert_eq!(
        assert_jsonrpc_ok(&init_json, 1, "combined /mcp init")["serverInfo"]["name"].as_str(),
        Some("romcp")
    );

    let notif = client
        .post(format!("{base}/mcp"))
        .header("Accept", "application/json, text/event-stream")
        .header("Content-Type", "application/json")
        .header("Mcp-Session-Id", &session_id)
        .json(&initialized_notification())
        .send()
        .await
        .expect("combined /mcp notifications/initialized");
    assert_eq!(notif.status(), StatusCode::ACCEPTED);

    let mcp_stats_resp = client
        .post(format!("{base}/mcp"))
        .header("Accept", "application/json, text/event-stream")
        .header("Content-Type", "application/json")
        .header("Mcp-Session-Id", &session_id)
        .json(&tools_call_payload(2, "ref_stats", json!({})))
        .send()
        .await
        .expect("combined /mcp ref_stats");
    let (status, _, stats_json) = parse_streamable_http_response(mcp_stats_resp).await;
    assert_eq!(status, StatusCode::OK);
    let mcp_stats = extract_tool_json(&stats_json, 2, "combined /mcp ref_stats");
    assert!(mcp_stats["classes_present"].as_u64().unwrap_or(0) > 500);

    // (B) Legacy SSE (/sse + /message) on the SAME server
    let sse_resp = client
        .get(format!("{base}/sse"))
        .header("Accept", "text/event-stream")
        .send()
        .await
        .expect("combined GET /sse");
    assert_eq!(sse_resp.status(), StatusCode::OK);
    let mut sse = SseStreamReader::new(sse_resp);
    let endpoint_evt = sse.next_event().await;
    assert_eq!(endpoint_evt.event.as_deref(), Some("endpoint"));
    let sse_post_url = format!("{base}{}", endpoint_evt.data);

    assert_eq!(
        client
            .post(&sse_post_url)
            .json(&initialize_payload(10, "2024-11-05"))
            .send()
            .await
            .expect("combined SSE initialize")
            .status(),
        StatusCode::ACCEPTED
    );
    let sse_init = sse.next_message_for_id(10).await;
    assert_eq!(
        assert_jsonrpc_ok(&sse_init, 10, "combined SSE init")["serverInfo"]["name"].as_str(),
        Some("romcp")
    );
    assert_eq!(
        client
            .post(&sse_post_url)
            .json(&initialized_notification())
            .send()
            .await
            .expect("combined SSE initialized")
            .status(),
        StatusCode::ACCEPTED
    );
    assert_eq!(
        client
            .post(&sse_post_url)
            .json(&tools_call_payload(
                11,
                "ref_get_enum",
                json!({ "name": "Material" }),
            ))
            .send()
            .await
            .expect("combined SSE ref_get_enum")
            .status(),
        StatusCode::ACCEPTED
    );
    let sse_enum_msg = sse.next_message_for_id(11).await;
    let sse_enum = extract_tool_json(&sse_enum_msg, 11, "combined SSE ref_get_enum");
    assert_eq!(sse_enum["enum"]["name"].as_str(), Some("Material"));

    // (C) WebSocket (/ws) on the SAME server
    let mut ws_req = format!("ws://{addr}/ws")
        .into_client_request()
        .expect("combined WS request");
    ws_req.headers_mut().insert(
        "Sec-WebSocket-Protocol",
        "mcp".parse().expect("valid header value"),
    );
    let (ws_stream, ws_resp) = timeout(REQUEST_TIMEOUT, connect_async(ws_req))
        .await
        .expect("combined WS connect timeout")
        .expect("combined WS connect failed");
    assert_eq!(
        ws_resp
            .headers()
            .get("sec-websocket-protocol")
            .and_then(|v| v.to_str().ok()),
        Some("mcp")
    );
    let (mut ws_sink, mut ws_rx) = ws_stream.split();
    let ws_init = ws_request(
        &mut ws_sink,
        &mut ws_rx,
        &initialize_payload(20, "2025-03-26"),
        20,
    )
    .await;
    assert_eq!(
        assert_jsonrpc_ok(&ws_init, 20, "combined WS init")["serverInfo"]["name"].as_str(),
        Some("romcp")
    );
    ws_sink
        .send(WsMessage::text(
            serde_json::to_string(&initialized_notification()).unwrap(),
        ))
        .await
        .expect("combined WS initialized");
    let ws_res = ws_request(
        &mut ws_sink,
        &mut ws_rx,
        &resources_read_payload(21, "roblox://ref/stats"),
        21,
    )
    .await;
    let ws_res_body = assert_jsonrpc_ok(&ws_res, 21, "combined WS resources/read");
    let ws_stats: Value = serde_json::from_str(
        ws_res_body["contents"][0]["text"]
            .as_str()
            .expect("combined WS stats text"),
    )
    .expect("parse combined WS stats JSON");
    assert!(ws_stats["classes_present"].as_u64().unwrap_or(0) > 500);

    let _ = ws_sink.send(WsMessage::Close(None)).await;
    drop(ws_sink);
    drop(ws_rx);
    drop(sse);
    shutdown_server(ct, handle).await;
}

// =============================================================================
// 6. Raw TCP Socket Transport
// =============================================================================

#[tokio::test]
#[ignore = "requires live Roblox documentation services"]
async fn raw_tcp_transport_live() {
    let server = RomcpServer::new().expect("create RomcpServer");
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind TCP 127.0.0.1:0");
    let addr = listener.local_addr().expect("TCP local_addr");

    let ct = CancellationToken::new();
    let task_ct = ct.clone();
    let handle =
        tokio::spawn(async move { socket::serve_tcp_listener(server, listener, task_ct).await });

    let stream = timeout(Duration::from_secs(5), TcpStream::connect(addr))
        .await
        .expect("TCP connect timeout")
        .expect("TCP connect failed");
    let (reader, writer) = stream.into_split();
    let mut client = NdjsonClient::new(reader, writer);

    // initialize
    let init_resp = client
        .request(&initialize_payload(1, "2025-03-26"), 1)
        .await;
    let init_res = assert_jsonrpc_ok(&init_resp, 1, "tcp initialize");
    assert_eq!(init_res["serverInfo"]["name"].as_str(), Some("romcp"));

    // notifications/initialized
    client.send(&initialized_notification()).await;

    // tools/list
    let list_resp = client.request(&tools_list_payload(2), 2).await;
    let list_res = assert_jsonrpc_ok(&list_resp, 2, "tcp tools/list");
    assert_eq!(list_res["tools"].as_array().expect("tools array").len(), 15);

    // tools/call ref_stats
    let stats_resp = client
        .request(&tools_call_payload(3, "ref_stats", json!({})), 3)
        .await;
    let stats = extract_tool_json(&stats_resp, 3, "tcp ref_stats");
    assert!(
        stats["classes_present"].as_u64().unwrap_or(0) > 500,
        "expected classes_present > 500 over TCP, got: {stats}"
    );

    drop(client);
    shutdown_server(ct, handle).await;
}

// =============================================================================
// 7. Unix Domain Socket Transport
// =============================================================================

#[cfg(unix)]
#[tokio::test]
#[ignore = "requires live Roblox documentation services"]
async fn unix_domain_socket_transport_live() {
    let server = RomcpServer::new().expect("create RomcpServer");
    let socket_path = PathBuf::from(format!("/tmp/opencode/romcp-test-{}.sock", Uuid::new_v4()));

    let ct = CancellationToken::new();
    let task_ct = ct.clone();
    let serve_path = socket_path.clone();
    let handle = tokio::spawn(async move { socket::serve_unix(server, serve_path, task_ct).await });

    // Wait for the Unix socket file to be created and accepting connections
    let deadline = Instant::now() + Duration::from_secs(5);
    let stream = loop {
        match UnixStream::connect(&socket_path).await {
            Ok(s) => break s,
            Err(_) if Instant::now() < deadline => sleep(Duration::from_millis(25)).await,
            Err(e) => panic!(
                "failed to connect to Unix socket at {}: {e}",
                socket_path.display()
            ),
        }
    };

    let (reader, writer) = stream.into_split();
    let mut client = NdjsonClient::new(reader, writer);

    // initialize
    let init_resp = client
        .request(&initialize_payload(1, "2025-03-26"), 1)
        .await;
    let init_res = assert_jsonrpc_ok(&init_resp, 1, "unix initialize");
    assert_eq!(init_res["serverInfo"]["name"].as_str(), Some("romcp"));

    // notifications/initialized
    client.send(&initialized_notification()).await;

    // tools/list
    let list_resp = client.request(&tools_list_payload(2), 2).await;
    let list_res = assert_jsonrpc_ok(&list_resp, 2, "unix tools/list");
    assert_eq!(list_res["tools"].as_array().expect("tools array").len(), 15);

    // tools/call ref_get_class("Part")
    let part_resp = client
        .request(
            &tools_call_payload(3, "ref_get_class", json!({ "name": "Part" })),
            3,
        )
        .await;
    let part = extract_tool_json(&part_resp, 3, "unix ref_get_class");
    assert_eq!(part["class"]["name"].as_str(), Some("Part"));

    drop(client);
    shutdown_server(ct, handle).await;

    // Assert socket file is cleaned up on cancellation
    assert!(
        !socket_path.exists(),
        "Unix socket file was not cleaned up after cancellation: {}",
        socket_path.display()
    );
}

// =============================================================================
// 8. CLI Binary `--help` and `--transport http` End-to-End
// =============================================================================

#[tokio::test]
async fn cli_binary_help_and_http_mode() {
    // 1. Check `--help` output
    let help_out = romcp_command()
        .arg("--help")
        .output()
        .await
        .expect("run romcp --help");
    assert!(
        help_out.status.success(),
        "romcp --help exited with non-zero status: {}",
        help_out.status
    );
    let help_text = String::from_utf8(help_out.stdout).expect("UTF-8 --help stdout");
    for expected in ["streamable-http", "sse", "ws", "http", "tcp", "stdio"] {
        assert!(
            help_text.contains(expected),
            "romcp --help output missing transport '{expected}':\n{help_text}"
        );
    }

    #[cfg(unix)]
    assert!(help_text.contains("unix"), "missing Unix socket transport");

    // Let romcp bind port 0 itself, so no other process can claim a probed port.
    let mut child = romcp_command()
        .args(["--transport", "http", "--bind", "127.0.0.1:0"])
        .env("RUST_LOG", "romcp=info")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn romcp --transport http");
    let mut logs = BufReader::new(child.stderr.take().expect("piped stderr")).lines();
    let addr: SocketAddr = timeout(Duration::from_secs(10), async {
        while let Some(line) = logs.next_line().await.expect("read startup log") {
            if let Some(addr) = line
                .split_whitespace()
                .find_map(|s| s.strip_prefix("local_addr="))
            {
                return addr.parse().expect("parse bound socket address");
            }
        }
        panic!("romcp exited without reporting its bound address");
    })
    .await
    .expect("timed out waiting for romcp to bind");
    assert!(addr.ip().is_loopback());
    assert_ne!(addr.port(), 0);
    let base = format!("http://{addr}");

    let client = http_client();

    // Poll GET /health until ready
    let deadline = Instant::now() + Duration::from_secs(10);
    let health: Value = loop {
        match client.get(format!("{base}/health")).send().await {
            Ok(resp) if resp.status() == StatusCode::OK => {
                break resp.json().await.expect("parse CLI /health JSON");
            }
            _ if Instant::now() < deadline => {
                if let Some(exit) = child.try_wait().expect("try_wait on romcp child") {
                    panic!("romcp --transport http exited early with {exit}");
                }
                sleep(Duration::from_millis(50)).await;
            }
            Err(e) => panic!("romcp --transport http failed to become healthy at {base}: {e}"),
            Ok(resp) => panic!(
                "romcp --transport http /health returned unexpected status {}",
                resp.status()
            ),
        }
    };
    assert_eq!(health["status"].as_str(), Some("ok"));
    assert_eq!(health["mode"].as_str(), Some("http"));

    // POST /mcp initialize
    let init_resp = client
        .post(format!("{base}/mcp"))
        .header("Accept", "application/json, text/event-stream")
        .header("Content-Type", "application/json")
        .json(&initialize_payload(1, "2025-03-26"))
        .send()
        .await
        .expect("CLI POST /mcp initialize");
    let (status, headers, init_json) = parse_streamable_http_response(init_resp).await;
    assert_eq!(status, StatusCode::OK);
    let session_id = headers
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .expect("CLI /mcp Mcp-Session-Id")
        .to_string();
    assert_eq!(
        assert_jsonrpc_ok(&init_json, 1, "CLI initialize")["serverInfo"]["name"].as_str(),
        Some("romcp")
    );

    // POST /mcp notifications/initialized
    let notif_resp = client
        .post(format!("{base}/mcp"))
        .header("Accept", "application/json, text/event-stream")
        .header("Content-Type", "application/json")
        .header("Mcp-Session-Id", &session_id)
        .json(&initialized_notification())
        .send()
        .await
        .expect("CLI POST /mcp notifications/initialized");
    assert_eq!(notif_resp.status(), StatusCode::ACCEPTED);

    // POST /mcp tools/list -> 15 tools
    let list_resp = client
        .post(format!("{base}/mcp"))
        .header("Accept", "application/json, text/event-stream")
        .header("Content-Type", "application/json")
        .header("Mcp-Session-Id", &session_id)
        .json(&tools_list_payload(2))
        .send()
        .await
        .expect("CLI POST /mcp tools/list");
    let (status, _, list_json) = parse_streamable_http_response(list_resp).await;
    assert_eq!(status, StatusCode::OK);
    let list_res = assert_jsonrpc_ok(&list_json, 2, "CLI tools/list");
    assert_eq!(list_res["tools"].as_array().expect("tools array").len(), 15);

    // Kill child cleanly
    child.kill().await.expect("kill romcp child");
    let _ = timeout(Duration::from_secs(5), child.wait())
        .await
        .expect("wait for killed romcp child");
}
