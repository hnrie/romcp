use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::Result;
use clap::{CommandFactory, Parser, error::ErrorKind};
use romcp::server::RomcpServer;
use romcp::transport::{TransportConfig, TransportMode, run_server};
use tracing_subscriber::EnvFilter;

/// Serve Roblox Creator Docs and API Reference over MCP.
#[derive(Debug, Parser)]
#[command(
    name = "romcp",
    version,
    about,
    after_help = "Examples:
  romcp                                Start a local stdio server
  romcp --transport http               Serve all HTTP endpoints on 127.0.0.1:8080
  romcp --transport http --check-config  Validate configuration without starting a server"
)]
struct Cli {
    /// Validate configuration and exit without binding a listener or contacting upstream services.
    #[arg(long)]
    check_config: bool,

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

impl From<Cli> for TransportConfig {
    fn from(cli: Cli) -> Self {
        Self {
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
        }
    }
}

/// Normalize static mount paths the same way the router does (e.g. "rpc/" becomes "/rpc").
fn mount_path(raw: &str, default: &str) -> Result<String, &'static str> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(default.to_owned());
    }
    if raw.contains("//")
        || raw.contains(['?', '#', '{', '}', '\\'])
        || raw.chars().any(char::is_whitespace)
    {
        return Err("expected a static URL path, such as /api/mcp");
    }
    let path = format!("/{}", raw.trim_matches('/'));
    if path
        .split('/')
        .any(|segment| matches!(segment, "." | "..") || segment.starts_with([':', '*']))
        || path.parse::<http::uri::PathAndQuery>().is_err()
    {
        return Err("expected a static URL path, such as /api/mcp");
    }
    Ok(path)
}

fn normalize_origin(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw == "null" {
        return Some(raw.to_owned());
    }
    let (_, authority) = raw.split_once("://")?;
    let authority = authority.strip_suffix('/').unwrap_or(authority);
    if authority.is_empty()
        || authority.contains(['/', '?', '#', '@', '\\', '*'])
        || raw.chars().any(char::is_whitespace)
    {
        return None;
    }
    let url = url::Url::parse(raw).ok()?;
    url.host_str()?;
    let origin = &url[..url::Position::BeforePath];
    http::HeaderValue::from_str(origin).ok()?;
    Some(origin.to_owned())
}

fn validate_config(config: &mut TransportConfig) -> Result<(), String> {
    let mode = config.mode;
    #[cfg(unix)]
    if mode == TransportMode::Unix && config.socket_path.as_os_str().is_empty() {
        return Err("--socket: expected a non-empty Unix socket path".to_owned());
    }
    if !(mode.enables_streamable_http() || mode.enables_sse() || mode.enables_ws()) {
        return Ok(());
    }

    let mut active = vec![("/health".to_owned(), "the health endpoint", "GET")];
    for (enabled, value, flag, default, method) in [
        (
            mode.enables_streamable_http(),
            &mut config.mcp_path,
            "--mcp-path",
            "/mcp",
            "ANY",
        ),
        (
            mode.enables_sse(),
            &mut config.sse_path,
            "--sse-path",
            "/sse",
            "GET",
        ),
        (
            mode.enables_sse(),
            &mut config.message_path,
            "--message-path",
            "/message",
            "POST",
        ),
        (
            mode.enables_ws(),
            &mut config.ws_path,
            "--ws-path",
            "/ws",
            "GET",
        ),
    ] {
        if !enabled {
            continue;
        }
        *value = mount_path(value, default).map_err(|msg| format!("{flag}: {msg}"))?;
        if method == "ANY" && value == "/" {
            return Err(format!("{flag}: use a non-root mount path, such as /mcp"));
        }
        for (other_path, other_flag, other_method) in &active {
            if other_path == value
                && (method == *other_method || method == "ANY" || *other_method == "ANY")
            {
                return Err(format!("{flag} conflicts with {other_flag} at {value}"));
            }
        }
        active.push((value.clone(), flag, method));
    }

    for origin in &mut config.allowed_origins {
        *origin = normalize_origin(origin).ok_or_else(||
            "--allowed-origins: expected an origin such as https://app.example.com (no path), or null; omit the option to allow any origin".to_owned()
        )?;
    }
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let check_only = cli.check_config;
    let mut config = TransportConfig::from(cli);
    if let Err(message) = validate_config(&mut config) {
        Cli::command()
            .error(ErrorKind::ValueValidation, message)
            .exit();
    }
    if check_only {
        eprintln!(
            "Configuration valid for {} transport.",
            config.mode.as_str()
        );
        return Ok(());
    }

    // Always route logs strictly to stderr so stdio JSON-RPC framing is never corrupted.
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn,romcp=info")),
        )
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .init();

    let server = RomcpServer::new().map_err(anyhow::Error::from)?;
    run_server(server, config)
        .await
        .inspect_err(|err| tracing::error!(error = ?err, "romcp server failed"))?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn http_config() -> TransportConfig {
        TransportConfig {
            mode: TransportMode::Http,
            ..Default::default()
        }
    }

    #[test]
    fn cli_definition_is_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn normalizes_routes_and_origins_for_http() {
        let mut cfg = http_config();
        cfg.mcp_path = "api/mcp/".into();
        cfg.allowed_origins = vec![" https://APP.example.com:443/ ".into(), "null".into()];
        validate_config(&mut cfg).unwrap();
        assert_eq!(cfg.mcp_path, "/api/mcp");
        assert_eq!(cfg.allowed_origins, ["https://app.example.com", "null"]);
    }

    #[test]
    fn rejects_bad_active_routes_but_not_unused_paths() {
        let mut cfg = http_config();
        for raw in [
            "/",
            "/{project}",
            "rpc?version=1",
            "health/",
            "/ws",
            "/v1/:name",
        ] {
            cfg.mcp_path = raw.into();
            assert!(
                validate_config(&mut cfg)
                    .unwrap_err()
                    .contains("--mcp-path")
            );
        }
        cfg.mode = TransportMode::Ws;
        cfg.mcp_path = "/".into();
        validate_config(&mut cfg).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn requires_a_socket_path_for_unix_only() {
        let mut cfg = TransportConfig {
            mode: TransportMode::Unix,
            socket_path: PathBuf::new(),
            ..Default::default()
        };
        assert!(validate_config(&mut cfg).unwrap_err().contains("--socket"));
        cfg.mode = TransportMode::Stdio;
        validate_config(&mut cfg).unwrap();
    }

    #[test]
    fn permits_distinct_methods_on_the_same_sse_endpoint() {
        let mut cfg = http_config();
        cfg.message_path = cfg.sse_path.clone();
        validate_config(&mut cfg).unwrap();
    }

    #[test]
    fn rejects_non_origin_values() {
        for raw in [
            "",
            "*",
            "app.example.com",
            "https://app.example.com/project",
            "https://app.example.com?x",
        ] {
            assert_eq!(normalize_origin(raw), None, "{raw}");
        }
    }
}
