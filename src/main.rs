use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::Result;
use clap::Parser;
use romcp::server::RomcpServer;
use romcp::transport::{TransportConfig, TransportMode, run_server};
use tracing_subscriber::EnvFilter;

/// Live Roblox MCP server for https://create.roblox.com/docs and https://robloxapi.github.io/ref/
/// supporting all MCP transports: stdio, Streamable HTTP, legacy HTTP+SSE, WebSocket, combined HTTP,
/// TCP socket, and Unix domain socket.
#[derive(Debug, Parser)]
#[command(name = "romcp", version, about)]
struct Cli {
    /// MCP transport to run (`stdio`, `streamable-http`, `sse`, `ws`, `http`, `tcp`, `unix`).
    /// `http` exposes Streamable HTTP (`/mcp`), legacy HTTP+SSE (`/sse` + `/message`),
    /// WebSocket (`/ws`), and `/health` simultaneously on one port.
    #[arg(short, long, value_enum, env = "ROMCP_TRANSPORT", default_value_t = TransportMode::Stdio)]
    transport: TransportMode,

    /// Bind address for HTTP/Streamable HTTP/SSE/WS/TCP transports.
    #[arg(short, long, env = "ROMCP_BIND", default_value = "127.0.0.1:8080")]
    bind: SocketAddr,

    /// Socket path for Unix domain socket transport (`--transport unix`).
    #[arg(long, env = "ROMCP_SOCKET", default_value = "/tmp/romcp.sock")]
    socket: PathBuf,

    /// Mount path for Streamable HTTP endpoint.
    #[arg(long, env = "ROMCP_MCP_PATH", default_value = "/mcp")]
    mcp_path: String,

    /// Mount path for legacy HTTP+SSE stream endpoint.
    #[arg(long, env = "ROMCP_SSE_PATH", default_value = "/sse")]
    sse_path: String,

    /// Mount path for legacy HTTP+SSE client POST message endpoint.
    #[arg(long, env = "ROMCP_MESSAGE_PATH", default_value = "/message")]
    message_path: String,

    /// Mount path for WebSocket MCP endpoint.
    #[arg(long, env = "ROMCP_WS_PATH", default_value = "/ws")]
    ws_path: String,

    /// Run Streamable HTTP in pure stateless mode (disables `Mcp-Session-Id` legacy session mode).
    #[arg(long, env = "ROMCP_STATELESS", default_value_t = false)]
    stateless: bool,

    /// Prefer `application/json` responses instead of SSE when running stateless Streamable HTTP.
    #[arg(long, env = "ROMCP_JSON_RESPONSE", default_value_t = false)]
    json_response: bool,

    /// Additional allowed Host headers for Streamable HTTP DNS-rebinding protection (comma-separated).
    #[arg(long, env = "ROMCP_ALLOWED_HOSTS", value_delimiter = ',')]
    allowed_hosts: Vec<String>,

    /// Disable Host header validation on Streamable HTTP (useful behind reverse proxies or in Docker).
    #[arg(long, env = "ROMCP_ALLOW_ALL_HOSTS", default_value_t = false)]
    allow_all_hosts: bool,

    /// Allowed Origin headers for HTTP/Streamable HTTP CORS & Origin validation (comma-separated).
    #[arg(long, env = "ROMCP_ALLOWED_ORIGINS", value_delimiter = ',')]
    allowed_origins: Vec<String>,

    /// SSE keep-alive interval in seconds (0 disables keep-alive comments).
    #[arg(long, env = "ROMCP_SSE_KEEP_ALIVE_SECS", default_value_t = 15)]
    sse_keep_alive_secs: u64,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    // Always route logs strictly to stderr so stdio JSON-RPC framing is never corrupted.
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn,romcp=info")),
        )
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .init();

    let server = RomcpServer::new().map_err(anyhow::Error::from)?;
    let config = TransportConfig {
        mode: cli.transport,
        bind: cli.bind,
        socket_path: cli.socket,
        mcp_path: cli.mcp_path,
        sse_path: cli.sse_path,
        message_path: cli.message_path,
        ws_path: cli.ws_path,
        stateless: cli.stateless,
        json_response: cli.json_response,
        allowed_hosts: cli.allowed_hosts,
        allow_all_hosts: cli.allow_all_hosts,
        allowed_origins: cli.allowed_origins,
        sse_keep_alive_secs: cli.sse_keep_alive_secs,
    };

    run_server(server, config)
        .await
        .inspect_err(|err| tracing::error!(error = ?err, "romcp server failed"))?;

    Ok(())
}
