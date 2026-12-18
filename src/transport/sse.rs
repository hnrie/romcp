use std::collections::HashMap;
use std::convert::Infallible;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::response::sse::{Event, KeepAlive, Sse};
use rmcp::model::{ClientJsonRpcMessage, ServerJsonRpcMessage};
use rmcp::transport::Transport;
use rmcp::{RoleServer, ServiceExt};
use serde::Deserialize;
use tokio::sync::{RwLock, mpsc};
use tokio_util::sync::CancellationToken;
use tracing::{debug, error, info, warn};
use uuid::Uuid;

use crate::server::RomcpServer;

const CHANNEL_CAPACITY: usize = 64;

/// Shared state for the legacy MCP HTTP+SSE (2024-11-05) transport.
#[derive(Clone)]
pub struct LegacySseState {
    server: RomcpServer,
    message_path: String,
    sessions: Arc<RwLock<HashMap<String, mpsc::Sender<ClientJsonRpcMessage>>>>,
    ct: CancellationToken,
    keep_alive: Option<Duration>,
}

impl LegacySseState {
    pub fn new(server: RomcpServer, message_path: String, ct: CancellationToken) -> Self {
        Self {
            server,
            message_path,
            sessions: Arc::new(RwLock::new(HashMap::new())),
            ct,
            keep_alive: Some(Duration::from_secs(15)),
        }
    }

    pub(super) fn with_keep_alive(mut self, interval: Option<Duration>) -> Self {
        self.keep_alive = interval;
        self
    }
}

#[derive(Debug, Deserialize)]
pub struct SseMessageQuery {
    #[serde(rename = "sessionId")]
    pub session_id: Option<String>,
    #[serde(rename = "session_id")]
    pub session_id_snake: Option<String>,
}

impl SseMessageQuery {
    fn resolve(&self) -> Option<&str> {
        [self.session_id.as_deref(), self.session_id_snake.as_deref()]
            .into_iter()
            .flatten()
            .map(str::trim)
            .find(|id| !id.is_empty())
    }
}

#[derive(Debug, thiserror::Error)]
enum SseTransportError {
    #[error("SSE outbound channel closed")]
    Closed,
}

struct LegacySseTransport {
    tx_out: mpsc::Sender<ServerJsonRpcMessage>,
    rx_in: mpsc::Receiver<ClientJsonRpcMessage>,
}

impl Transport<RoleServer> for LegacySseTransport {
    type Error = SseTransportError;

    fn send(
        &mut self,
        item: ServerJsonRpcMessage,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send + 'static {
        let tx = self.tx_out.clone();
        async move { tx.send(item).await.map_err(|_| SseTransportError::Closed) }
    }

    async fn receive(&mut self) -> Option<ClientJsonRpcMessage> {
        self.rx_in.recv().await
    }

    async fn close(&mut self) -> Result<(), Self::Error> {
        self.rx_in.close();
        Ok(())
    }
}

/// `GET /sse` handler for legacy MCP 2024-11-05 HTTP+SSE clients.
///
/// Immediately emits `event: endpoint` pointing to `<message_path>?sessionId=<id>`,
/// then streams every server JSON-RPC response/notification as `event: message`.
pub async fn handle_sse_connect(State(state): State<LegacySseState>) -> impl IntoResponse {
    let session_id = Uuid::new_v4().to_string();
    let (tx_in, rx_in) = mpsc::channel::<ClientJsonRpcMessage>(CHANNEL_CAPACITY);
    let (tx_out, rx_out) = mpsc::channel::<ServerJsonRpcMessage>(CHANNEL_CAPACITY);

    state
        .sessions
        .write()
        .await
        .insert(session_id.clone(), tx_in);

    let session_ct = state.ct.child_token();
    let server = state.server.clone();
    let task_session_id = session_id.clone();
    let task_sessions = Arc::clone(&state.sessions);
    let task_ct = session_ct.clone();

    tokio::spawn(async move {
        let transport = LegacySseTransport { tx_out, rx_in };
        match server.serve_with_ct(transport, task_ct.child_token()).await {
            Ok(running) => {
                let result = running.waiting().await;
                debug!(session_id = %task_session_id, ?result, "legacy SSE MCP session finished");
            }
            Err(err) if !task_ct.is_cancelled() => {
                warn!(session_id = %task_session_id, ?err, "legacy SSE MCP session handshake/run error");
            }
            Err(_) => {}
        }
        task_sessions.write().await.remove(&task_session_id);
    });

    let endpoint_uri = format!("{}?sessionId={}", state.message_path, session_id);
    info!("legacy SSE client connected");

    // Dropping the response interrupts even an unfinished handshake; the single
    // owner task above removes the map entry. No async work is spawned in Drop.
    let guard = session_ct.clone().drop_guard();

    let stream = futures::stream::unfold(
        (Some(endpoint_uri), rx_out, session_ct, guard),
        |(mut pending_endpoint, mut rx_out, ct, guard)| async move {
            if let Some(endpoint) = pending_endpoint.take() {
                let evt = Event::default().event("endpoint").data(endpoint);
                return Some((Ok::<_, Infallible>(evt), (None, rx_out, ct, guard)));
            }

            tokio::select! {
                _ = ct.cancelled() => None,
                maybe_msg = rx_out.recv() => {
                    let msg = maybe_msg?;
                    match serde_json::to_string(&msg) {
                        Ok(json) => {
                            let evt = Event::default().event("message").data(json);
                            Some((Ok(evt), (None, rx_out, ct, guard)))
                        }
                        Err(err) => {
                            error!(error = %err, "failed to serialize server JSON-RPC message for SSE");
                            None
                        }
                    }
                }
            }
        },
    );

    let response = Sse::new(stream);
    match state.keep_alive {
        Some(interval) => response
            .keep_alive(KeepAlive::new().interval(interval).text("keep-alive"))
            .into_response(),
        None => response.into_response(),
    }
}

/// `POST /message?sessionId=<id>` handler for legacy MCP 2024-11-05 HTTP+SSE clients.
pub async fn handle_sse_message(
    State(state): State<LegacySseState>,
    Query(query): Query<SseMessageQuery>,
    body: axum::body::Bytes,
) -> impl IntoResponse {
    let Some(session_id) = query.resolve() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "missing sessionId query parameter" })),
        )
            .into_response();
    };

    let msg: ClientJsonRpcMessage = match serde_json::from_slice(&body) {
        Ok(m) => m,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": format!("invalid JSON-RPC message: {err}") })),
            )
                .into_response();
        }
    };

    let sender = state.sessions.read().await.get(session_id).cloned();
    let Some(sender) = sender else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": format!("unknown or closed SSE session: {session_id}") })),
        )
            .into_response();
    };

    if sender.send(msg).await.is_err() {
        state.sessions.write().await.remove(session_id);
        return (
            StatusCode::GONE,
            Json(serde_json::json!({ "error": format!("SSE session closed: {session_id}") })),
        )
            .into_response();
    }

    (StatusCode::ACCEPTED, "Accepted").into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;
    use tokio::time::timeout;

    #[test]
    fn session_query_accepts_nonblank_alias_and_prefers_canonical_id() {
        for (canonical, expected) in [(" ", "fallback"), (" first ", "first")] {
            let q = SseMessageQuery {
                session_id: Some(canonical.to_owned()),
                session_id_snake: Some("fallback".to_owned()),
            };
            assert_eq!(q.resolve(), Some(expected));
        }
    }

    #[tokio::test]
    async fn custom_keep_alive_and_shutdown_before_initialization() {
        let ct = CancellationToken::new();
        let state = LegacySseState::new(RomcpServer::new().unwrap(), "/submit".into(), ct.clone())
            .with_keep_alive(Some(Duration::from_millis(5)));
        let mut body = handle_sse_connect(State(state.clone()))
            .await
            .into_response()
            .into_body()
            .into_data_stream();
        let endpoint = body.next().await.unwrap().unwrap();
        assert!(
            std::str::from_utf8(&endpoint)
                .unwrap()
                .contains("/submit?sessionId=")
        );
        let heartbeat = timeout(Duration::from_secs(2), body.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(
            std::str::from_utf8(&heartbeat)
                .unwrap()
                .contains("keep-alive")
        );
        ct.cancel();
        assert!(
            timeout(Duration::from_secs(2), body.next())
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn dropping_uninitialized_response_releases_session() {
        let state = LegacySseState::new(
            RomcpServer::new().unwrap(),
            "/message".into(),
            CancellationToken::new(),
        )
        .with_keep_alive(None);
        let response = handle_sse_connect(State(state.clone())).await;
        assert_eq!(state.sessions.read().await.len(), 1);
        drop(response);
        timeout(Duration::from_secs(2), async {
            while !state.sessions.read().await.is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("response drop should cancel the handshake and release its session");
    }
}
