use std::future::Future;
use std::sync::Arc;

use axum::extract::ws::{Message, Utf8Bytes, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::response::IntoResponse;
use futures::stream::{SplitSink, SplitStream};
use futures::{SinkExt, StreamExt};
use rmcp::model::{ClientJsonRpcMessage, ServerJsonRpcMessage};
use rmcp::transport::Transport;
use rmcp::{RoleServer, ServiceExt};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use crate::server::RomcpServer;

#[derive(Clone)]
pub struct WsState {
    server: RomcpServer,
    ct: CancellationToken,
}

impl WsState {
    pub fn new(server: RomcpServer, ct: CancellationToken) -> Self {
        Self { server, ct }
    }
}

#[derive(Debug, thiserror::Error)]
enum WsTransportError {
    #[error("WebSocket error: {0}")]
    Axum(#[from] axum::Error),
    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),
}

struct WsTransport {
    sink: Arc<Mutex<SplitSink<WebSocket, Message>>>,
    stream: SplitStream<WebSocket>,
    ct: CancellationToken,
}

impl Transport<RoleServer> for WsTransport {
    type Error = WsTransportError;

    fn send(
        &mut self,
        item: ServerJsonRpcMessage,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send + 'static {
        let sink = Arc::clone(&self.sink);
        async move {
            let json = serde_json::to_string(&item)?;
            let mut guard = sink.lock().await;
            guard.send(Message::Text(Utf8Bytes::from(json))).await?;
            Ok(())
        }
    }

    async fn receive(&mut self) -> Option<ClientJsonRpcMessage> {
        loop {
            let next = tokio::select! {
                _ = self.ct.cancelled() => return None,
                frame = self.stream.next() => frame,
            };

            match next? {
                Ok(Message::Text(text)) => {
                    let trimmed = text.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    match serde_json::from_str::<ClientJsonRpcMessage>(trimmed) {
                        Ok(msg) => return Some(msg),
                        Err(err) => {
                            warn!(error = %err, "ignoring invalid JSON-RPC text frame on WebSocket");
                        }
                    }
                }
                Ok(Message::Binary(bytes)) => {
                    match serde_json::from_slice::<ClientJsonRpcMessage>(&bytes) {
                        Ok(msg) => return Some(msg),
                        Err(err) => {
                            warn!(error = %err, "ignoring invalid JSON-RPC binary frame on WebSocket");
                        }
                    }
                }
                Ok(Message::Ping(payload)) => {
                    let mut guard = self.sink.lock().await;
                    let _ = guard.send(Message::Pong(payload)).await;
                }
                Ok(Message::Pong(_)) => {}
                Ok(Message::Close(_)) => return None,
                Err(err) => {
                    debug!(error = %err, "WebSocket receive error; closing session");
                    return None;
                }
            }
        }
    }

    async fn close(&mut self) -> Result<(), Self::Error> {
        let mut guard = self.sink.lock().await;
        let _ = guard.send(Message::Close(None)).await;
        let _ = guard.close().await;
        Ok(())
    }
}

/// `GET /ws` WebSocket upgrade handler for MCP over WebSocket clients.
///
/// Negotiates the `mcp` WebSocket subprotocol when offered by the client.
pub async fn handle_ws_upgrade(
    ws: WebSocketUpgrade,
    State(state): State<WsState>,
) -> impl IntoResponse {
    ws.protocols(["mcp"]).on_upgrade(move |socket| async move {
        info!("WebSocket MCP client connected");
        let (sink, stream) = socket.split();
        let transport = WsTransport {
            sink: Arc::new(Mutex::new(sink)),
            stream,
            ct: state.ct.child_token(),
        };

        match state.server.clone().serve(transport).await {
            Ok(running) => {
                let res = running.waiting().await;
                debug!(?res, "WebSocket MCP session ended");
            }
            Err(err) => {
                warn!(error = ?err, "WebSocket MCP session error");
            }
        }
    })
}
