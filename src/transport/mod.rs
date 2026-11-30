pub mod socket;
pub mod sse;
pub mod ws;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use axum::routing::{get, post};
use axum::{Json, Router};
use clap::ValueEnum;
use http::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderName};
use http::Method;
use rmcp::ServiceExt;
use rmcp::transport::stdio_pipes;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use serde::Serialize;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use tower_http::cors::{AllowOrigin, Any, CorsLayer};
use tracing::info;

use crate::server::RomcpServer;
use crate::transport::sse::{LegacySseState, handle_sse_connect, handle_sse_message};
use crate::transport::ws::{WsState, handle_ws_upgrade};

/// All supported MCP transport modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum TransportMode {
    /// Standard MCP local transport over stdin/stdout (default).
    Stdio,
    /// Official MCP Streamable HTTP transport (POST/GET/DELETE on `/mcp`).
    StreamableHttp,
    /// Legacy MCP 2024-11-05 HTTP+SSE transport (`GET /sse` + `POST /message`).
    Sse,
    /// Bidirectional MCP over WebSocket (`GET /ws`).
    Ws,
    /// Combined HTTP server exposing Streamable HTTP (`/mcp`), legacy HTTP+SSE (`/sse` + `/message`),
    /// WebSocket (`/ws`), and `/health` simultaneously on one port.
    Http,
    /// Multi-client newline-delimited JSON-RPC over raw TCP sockets.
    Tcp,
    /// Multi-client newline-delimited JSON-RPC over a Unix domain socket.
    #[cfg(unix)]
    Unix,
}

impl TransportMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stdio => "stdio",
            Self::StreamableHttp => "streamable-http",
            Self::Sse => "sse",
            Self::Ws => "ws",
            Self::Http => "http",
            Self::Tcp => "tcp",
            #[cfg(unix)]
            Self::Unix => "unix",
        }
    }

    pub fn enables_streamable_http(self) -> bool {
        matches!(self, Self::StreamableHttp | Self::Http)
    }

    pub fn enables_sse(self) -> bool {
        matches!(self, Self::Sse | Self::Http)
    }

    pub fn enables_ws(self) -> bool {
        matches!(self, Self::Ws | Self::Http)
    }
}

/// Complete transport runtime configuration.
#[derive(Debug, Clone)]
pub struct TransportConfig {
    pub mode: TransportMode,
    pub bind: SocketAddr,
    pub socket_path: PathBuf,
    pub mcp_path: String,
    pub sse_path: String,
    pub message_path: String,
    pub ws_path: String,
    pub stateless: bool,
    pub json_response: bool,
    pub allowed_hosts: Vec<String>,
    pub allow_all_hosts: bool,
    pub allowed_origins: Vec<String>,
    pub sse_keep_alive_secs: u64,
}

impl Default for TransportConfig {
    fn default() -> Self {
        Self {
            mode: TransportMode::Stdio,
            bind: "127.0.0.1:8080".parse().expect("valid default bind addr"),
            socket_path: PathBuf::from("/tmp/romcp.sock"),
            mcp_path: "/mcp".to_string(),
            sse_path: "/sse".to_string(),
            message_path: "/message".to_string(),
            ws_path: "/ws".to_string(),
            stateless: false,
            json_response: false,
            allowed_hosts: Vec::new(),
            allow_all_hosts: false,
            allowed_origins: Vec::new(),
            sse_keep_alive_secs: 15,
        }
    }
}

fn normalize_route_path(raw: &str, fallback: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return fallback.to_string();
    }
    let with_slash = if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        format!("/{trimmed}")
    };
    if with_slash.len() > 1 {
        with_slash.trim_end_matches('/').to_string()
    } else {
        with_slash
    }
}

#[derive(Debug, Clone, Serialize)]
struct HealthResponse {
    status: &'static str,
    server: &'static str,
    version: &'static str,
    mode: &'static str,
    endpoints: HealthEndpoints,
}

#[derive(Debug, Clone, Serialize)]
struct HealthEndpoints {
    #[serde(skip_serializing_if = "Option::is_none")]
    streamable_http: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sse: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sse_message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    websocket: Option<String>,
}

/// Builds the Axum HTTP `Router` for any HTTP-based MCP transport mode
/// (`StreamableHttp`, `Sse`, `Ws`, or combined `Http`).
pub fn build_http_router(
    server: RomcpServer,
    config: &TransportConfig,
    ct: CancellationToken,
) -> Router {
    let mcp_path = normalize_route_path(&config.mcp_path, "/mcp");
    let sse_path = normalize_route_path(&config.sse_path, "/sse");
    let message_path = normalize_route_path(&config.message_path, "/message");
    let ws_path = normalize_route_path(&config.ws_path, "/ws");

    let health = HealthResponse {
        status: "ok",
        server: "romcp",
        version: env!("CARGO_PKG_VERSION"),
        mode: config.mode.as_str(),
        endpoints: HealthEndpoints {
            streamable_http: config.mode.enables_streamable_http().then(|| mcp_path.clone()),
            sse: config.mode.enables_sse().then(|| sse_path.clone()),
            sse_message: config.mode.enables_sse().then(|| message_path.clone()),
            websocket: config.mode.enables_ws().then(|| ws_path.clone()),
        },
    };

    let mut router = Router::new().route(
        "/health",
        get(move || {
            let payload = health.clone();
            async move { Json(payload) }
        }),
    );

    if config.mode.enables_streamable_http() {
        let mut http_cfg = StreamableHttpServerConfig::default()
            .with_legacy_session_mode(!config.stateless)
            .with_json_response(config.json_response)
            .with_sse_keep_alive(if config.sse_keep_alive_secs > 0 {
                Some(Duration::from_secs(config.sse_keep_alive_secs))
            } else {
                None
            })
            .with_cancellation_token(ct.child_token());

        if config.allow_all_hosts {
            http_cfg = http_cfg.disable_allowed_hosts();
        } else {
            let mut hosts = vec![
                "localhost".to_string(),
                "127.0.0.1".to_string(),
                "::1".to_string(),
            ];
            let bind_ip = config.bind.ip().to_string();
            if !hosts.contains(&bind_ip) {
                hosts.push(bind_ip);
            }
            for h in &config.allowed_hosts {
                let trimmed = h.trim();
                if !trimmed.is_empty() && !hosts.iter().any(|x| x.eq_ignore_ascii_case(trimmed)) {
                    hosts.push(trimmed.to_string());
                }
            }
            http_cfg = http_cfg.with_allowed_hosts(hosts);
        }

        if !config.allowed_origins.is_empty() {
            http_cfg = http_cfg.with_allowed_origins(config.allowed_origins.clone());
        }

        let factory_server = server.clone();
        let streamable_service = StreamableHttpService::new(
            move || Ok(factory_server.clone()),
            Arc::new(LocalSessionManager::default()),
            http_cfg,
        );

        router = router.nest_service(&mcp_path, streamable_service);
    }

    if config.mode.enables_sse() {
        let sse_state = LegacySseState::new(server.clone(), message_path.clone(), ct.child_token());
        let sse_router = Router::new()
            .route(&sse_path, get(handle_sse_connect))
            .route(&message_path, post(handle_sse_message))
            .with_state(sse_state);
        router = router.merge(sse_router);
    }

    if config.mode.enables_ws() {
        let ws_state = WsState::new(server, ct.child_token());
        let ws_router = Router::new()
            .route(&ws_path, get(handle_ws_upgrade))
            .with_state(ws_state);
        router = router.merge(ws_router);
    }

    router.layer(build_cors_layer(&config.allowed_origins))
}

fn build_cors_layer(allowed_origins: &[String]) -> CorsLayer {
    let mcp_session_id = HeaderName::from_static("mcp-session-id");
    let mcp_protocol_version = HeaderName::from_static("mcp-protocol-version");
    let last_event_id = HeaderName::from_static("last-event-id");

    let cors = CorsLayer::new()
        .allow_methods([Method::GET, Method::POST, Method::DELETE, Method::OPTIONS])
        .allow_headers([
            ACCEPT,
            AUTHORIZATION,
            CONTENT_TYPE,
            mcp_session_id.clone(),
            mcp_protocol_version.clone(),
            last_event_id,
        ])
        .expose_headers([mcp_session_id, mcp_protocol_version]);

    if allowed_origins.is_empty() {
        cors.allow_origin(Any)
    } else {
        let parsed: Vec<http::HeaderValue> = allowed_origins
            .iter()
            .filter_map(|o| http::HeaderValue::from_str(o.trim()).ok())
            .collect();
        if parsed.is_empty() {
            cors.allow_origin(Any)
        } else {
            cors.allow_origin(AllowOrigin::list(parsed))
        }
    }
}

/// Serves an HTTP-based MCP transport on a pre-bound `TcpListener` until `ct` is cancelled.
pub async fn serve_http_listener(
    server: RomcpServer,
    listener: TcpListener,
    config: &TransportConfig,
    ct: CancellationToken,
) -> Result<()> {
    let router = build_http_router(server, config, ct.clone());
    let shutdown_ct = ct.clone();
    axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            shutdown_ct.cancelled().await;
        })
        .await
        .context("HTTP MCP server exited with error")
}

/// Runs `RomcpServer` using the selected `TransportConfig` until EOF or `SIGINT`/`SIGTERM`.
pub async fn run_server(server: RomcpServer, config: TransportConfig) -> Result<()> {
    match config.mode {
        TransportMode::Stdio => {
            info!(version = env!("CARGO_PKG_VERSION"), "Starting romcp on stdio transport");
            let service = server.serve(stdio_pipes()).await?;
            service.waiting().await?;
            Ok(())
        }
        TransportMode::StreamableHttp | TransportMode::Sse | TransportMode::Ws | TransportMode::Http => {
            let ct = spawn_shutdown_token();
            let listener = TcpListener::bind(config.bind)
                .await
                .with_context(|| format!("failed to bind HTTP listener on {}", config.bind))?;
            let local_addr = listener.local_addr()?;

            info!(
                version = env!("CARGO_PKG_VERSION"),
                mode = config.mode.as_str(),
                %local_addr,
                mcp_path = %config.mcp_path,
                sse_path = %config.sse_path,
                message_path = %config.message_path,
                ws_path = %config.ws_path,
                stateless = config.stateless,
                json_response = config.json_response,
                "Starting romcp HTTP MCP server"
            );

            serve_http_listener(server, listener, &config, ct).await
        }
        TransportMode::Tcp => {
            let ct = spawn_shutdown_token();
            socket::serve_tcp(server, config.bind, ct).await
        }
        #[cfg(unix)]
        TransportMode::Unix => {
            let ct = spawn_shutdown_token();
            socket::serve_unix(server, config.socket_path, ct).await
        }
    }
}

fn spawn_shutdown_token() -> CancellationToken {
    let ct = CancellationToken::new();
    let trigger = ct.clone();

    tokio::spawn(async move {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            let mut sigterm = signal(SignalKind::terminate()).ok();
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {
                    info!("received SIGINT; initiating graceful shutdown");
                }
                _ = async {
                    if let Some(ref mut s) = sigterm {
                        s.recv().await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {
                    info!("received SIGTERM; initiating graceful shutdown");
                }
            }
        }
        #[cfg(not(unix))]
        {
            let _ = tokio::signal::ctrl_c().await;
            info!("received Ctrl-C; initiating graceful shutdown");
        }
        trigger.cancel();
    });

    ct
}
