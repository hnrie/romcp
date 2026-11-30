use std::collections::HashMap;
use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::response::sse::{Event, KeepAlive, Sse};
use futures::Stream;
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
}

impl LegacySseState {
    pub fn new(server: RomcpServer, message_path: String, ct: CancellationToken) -> Self {
        Self {
            server,
            message_path,
            sessions: Arc::new(RwLock::new(HashMap::new())),
            ct,
        }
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
        self.session_id
            .as_deref()
            .or(self.session_id_snake.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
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
        async move {
            tx.send(item)
                .await
                .map_err(|_| SseTransportError::Closed)
        }
    }

    async fn receive(&mut self) -> Option<ClientJsonRpcMessage> {
        self.rx_in.recv().await
    }

    async fn close(&mut self) -> Result<(), Self::Error> {
        self.rx_in.close();
        Ok(())
    }
}

/// Ensures the session entry is removed from the session map whenever the SSE stream ends
/// or the client disconnects.
struct SessionCleanupGuard {
    session_id: String,
    sessions: Arc<RwLock<HashMap<String, mpsc::Sender<ClientJsonRpcMessage>>>>,
    session_ct: CancellationToken,
}

impl Drop for SessionCleanupGuard {
    fn drop(&mut self) {
        self.session_ct.cancel();
        let session_id = self.session_id.clone();
        let sessions = Arc::clone(&self.sessions);
        tokio::spawn(async move {
            sessions.write().await.remove(&session_id);
            debug!(%session_id, "legacy SSE session removed");
        });
    }
}

/// `GET /sse` handler for legacy MCP 2024-11-05 HTTP+SSE clients.
///
/// Immediately emits `event: endpoint` pointing to `<message_path>?sessionId=<id>`,
/// then streams every server JSON-RPC response/notification as `event: message`.
pub async fn handle_sse_connect(
    State(state): State<LegacySseState>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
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
        match server.serve(transport).await {
            Ok(running) => {
                tokio::select! {
                    res = running.waiting() => {
                        debug!(session_id = %task_session_id, ?res, "legacy SSE MCP session finished");
                    }
                    _ = task_ct.cancelled() => {
                        debug!(session_id = %task_session_id, "legacy SSE MCP session cancelled");
                    }
                }
            }
            Err(err) => {
                warn!(session_id = %task_session_id, error = ?err, "legacy SSE MCP session handshake/run error");
            }
        }
        task_sessions.write().await.remove(&task_session_id);
    });

    let endpoint_uri = format!("{}?sessionId={}", state.message_path, session_id);
    info!(%session_id, %endpoint_uri, "legacy SSE client connected");

    let guard = SessionCleanupGuard {
        session_id: session_id.clone(),
        sessions: Arc::clone(&state.sessions),
        session_ct: session_ct.clone(),
    };

    let stream = futures::stream::unfold(
        (Some(endpoint_uri), rx_out, session_ct, guard),
        |(mut pending_endpoint, mut rx_out, ct, guard)| async move {
            if let Some(endpoint) = pending_endpoint.take() {
                let evt = Event::default().event("endpoint").data(endpoint);
                return Some((Ok(evt), (None, rx_out, ct, guard)));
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

    let boxed: Pin<Box<dyn Stream<Item = Result<Event, Infallible>> + Send>> = Box::pin(stream);
    Sse::new(boxed).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("keep-alive"),
    )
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
