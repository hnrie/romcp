use std::net::SocketAddr;
#[cfg(unix)]
use std::path::PathBuf;

use anyhow::{Context, Result};
use rmcp::ServiceExt;
use tokio::net::TcpListener;
#[cfg(unix)]
use tokio::net::UnixListener;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use crate::server::RomcpServer;

/// Serves newline-delimited MCP JSON-RPC over raw TCP connections (multi-client).
pub async fn serve_tcp(
    server: RomcpServer,
    bind: SocketAddr,
    ct: CancellationToken,
) -> Result<()> {
    let listener = TcpListener::bind(bind)
        .await
        .with_context(|| format!("failed to bind TCP listener on {bind}"))?;
    let local_addr = listener.local_addr()?;
    info!(%local_addr, "romcp TCP MCP transport listening");

    serve_tcp_listener(server, listener, ct).await
}

/// Runs the TCP accept loop on a pre-bound `TcpListener` (handy for tests with port 0).
pub async fn serve_tcp_listener(
    server: RomcpServer,
    listener: TcpListener,
    ct: CancellationToken,
) -> Result<()> {
    loop {
        tokio::select! {
            _ = ct.cancelled() => {
                info!("TCP MCP transport shutting down");
                break;
            }
            accepted = listener.accept() => {
                let (stream, peer) = accepted?;
                let session_server = server.clone();
                let session_ct = ct.child_token();
                info!(%peer, "TCP MCP client connected");

                tokio::spawn(async move {
                    match session_server.serve(stream).await {
                        Ok(running) => {
                            tokio::select! {
                                res = running.waiting() => {
                                    debug!(%peer, ?res, "TCP MCP session finished");
                                }
                                _ = session_ct.cancelled() => {
                                    debug!(%peer, "TCP MCP session cancelled");
                                }
                            }
                        }
                        Err(err) => {
                            warn!(%peer, error = ?err, "TCP MCP session error");
                        }
                    }
                });
            }
        }
    }
    Ok(())
}

/// Serves newline-delimited MCP JSON-RPC over a Unix domain socket (multi-client).
#[cfg(unix)]
pub async fn serve_unix(
    server: RomcpServer,
    socket_path: PathBuf,
    ct: CancellationToken,
) -> Result<()> {
    if socket_path.exists() {
        std::fs::remove_file(&socket_path).with_context(|| {
            format!(
                "failed to remove stale Unix socket at {}",
                socket_path.display()
            )
        })?;
    }
    if let Some(parent) = socket_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).with_context(|| {
            format!(
                "failed to create parent directory for Unix socket {}",
                socket_path.display()
            )
        })?;
    }

    let listener = UnixListener::bind(&socket_path)
        .with_context(|| format!("failed to bind Unix socket at {}", socket_path.display()))?;
    info!(path = %socket_path.display(), "romcp Unix socket MCP transport listening");

    let result = serve_unix_listener(server, listener, ct).await;
    let _ = std::fs::remove_file(&socket_path);
    result
}

/// Runs the Unix socket accept loop on a pre-bound `UnixListener`.
#[cfg(unix)]
pub async fn serve_unix_listener(
    server: RomcpServer,
    listener: UnixListener,
    ct: CancellationToken,
) -> Result<()> {
    loop {
        tokio::select! {
            _ = ct.cancelled() => {
                info!("Unix socket MCP transport shutting down");
                break;
            }
            accepted = listener.accept() => {
                let (stream, _addr) = accepted?;
                let session_server = server.clone();
                let session_ct = ct.child_token();
                info!("Unix socket MCP client connected");

                tokio::spawn(async move {
                    match session_server.serve(stream).await {
                        Ok(running) => {
                            tokio::select! {
                                res = running.waiting() => {
                                    debug!(?res, "Unix socket MCP session finished");
                                }
                                _ = session_ct.cancelled() => {
                                    debug!("Unix socket MCP session cancelled");
                                }
                            }
                        }
                        Err(err) => {
                            warn!(error = ?err, "Unix socket MCP session error");
                        }
                    }
                });
            }
        }
    }
    Ok(())
}
