use std::future::Future;
use std::sync::Arc;

use axum::extract::State;
use axum::extract::ws::{Message, Utf8Bytes, WebSocket, WebSocketUpgrade};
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
            match self.stream.next().await? {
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
                // Axum automatically replies to ping control frames.
                Ok(Message::Ping(_) | Message::Pong(_)) => {}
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
        guard.close().await?;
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
        let ct = state.ct.child_token();
        let sink = Arc::new(Mutex::new(sink));
        let transport = WsTransport {
            sink: sink.clone(),
            stream,
        };

        match state.server.serve_with_ct(transport, ct.clone()).await {
            Ok(running) => {
                let res = running.waiting().await;
                debug!(?res, "WebSocket MCP session ended");
            }
            Err(err) => {
                if !ct.is_cancelled() {
                    warn!(error = ?err, "WebSocket MCP session error");
                }
                // No RunningService owns this failed/interrupted handshake. Finish
                // the WebSocket close exchange rather than just dropping the stream.
                let _ = sink.lock().await.close().await;
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::{TransportConfig, TransportMode, serve_http_listener};
    use std::time::Duration;
    use tokio::net::TcpListener;
    use tokio::time::timeout;
    use tokio_tungstenite::{connect_async, tungstenite};

    #[tokio::test]
    async fn ping_and_shutdown_before_mcp_initialize() {
        let ct = CancellationToken::new();
        let token = ct.clone();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let config = TransportConfig {
            mode: TransportMode::Ws,
            ..Default::default()
        };
        let server = RomcpServer::new().unwrap();
        let task =
            tokio::spawn(
                async move { serve_http_listener(server, listener, &config, token).await },
            );
        timeout(Duration::from_secs(5), async {
            let (mut socket, _) = connect_async(format!("ws://{addr}/ws")).await.unwrap();
            let payload = axum::body::Bytes::from_static(b"hello");
            socket
                .send(tungstenite::Message::Ping(payload.clone()))
                .await
                .unwrap();
            assert_eq!(
                socket.next().await.unwrap().unwrap(),
                tungstenite::Message::Pong(payload)
            );
            ct.cancel();
            // The HTTP upgrade succeeded, but there was no MCP initialize request.
            assert!(socket.next().await.unwrap().unwrap().is_close());
            task.await.unwrap().unwrap();
        })
        .await
        .expect("idle WebSocket should respond to ping and close on shutdown");
    }
}
