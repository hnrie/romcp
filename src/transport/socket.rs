#[cfg(unix)]
use std::path::PathBuf;
use std::{fmt::Debug, io, net::SocketAddr};

use anyhow::{Context, Result};
use rmcp::ServiceExt;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpListener;
#[cfg(unix)]
use tokio::net::UnixListener;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use crate::server::RomcpServer;

/// Serves newline-delimited MCP JSON-RPC over raw TCP connections (multi-client).
pub async fn serve_tcp(server: RomcpServer, bind: SocketAddr, ct: CancellationToken) -> Result<()> {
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
    serve_sessions(server, ct, || listener.accept()).await
}

// The listener owns its client tasks. Cancel initialization as well as established
// sessions, and wait for their transports to close before reporting shutdown.
async fn serve_sessions<S, P, A, F>(
    server: RomcpServer,
    ct: CancellationToken,
    mut accept: A,
) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    P: Debug + Send + 'static,
    A: FnMut() -> F,
    F: Future<Output = io::Result<(S, P)>>,
{
    let sessions_ct = ct.child_token();
    let _cancel_on_drop = sessions_ct.clone().drop_guard();
    let mut tasks = JoinSet::new();
    let result = loop {
        tokio::select! {
            _ = ct.cancelled() => break Ok(()),
            finished = tasks.join_next(), if !tasks.is_empty() => {
                if let Some(Err(err)) = finished {
                    warn!(%err, "socket MCP session task failed");
                }
            }
            accepted = accept() => {
                let (stream, peer) = match accepted {
                    Ok(connection) => connection,
                    Err(err) => break Err(err.into()),
                };
                let session = server.clone();
                let session_ct = sessions_ct.child_token();
                info!(?peer, "socket MCP client connected");
                tasks.spawn(async move {
                    match session.serve_with_ct(stream, session_ct.clone()).await {
                        Ok(running) => {
                            let result = running.waiting().await;
                            debug!(?peer, ?result, "socket MCP session finished");
                        }
                        Err(err) if !session_ct.is_cancelled() => {
                            warn!(?peer, ?err, "socket MCP session error");
                        }
                        Err(_) => {}
                    }
                });
            }
        }
    };
    sessions_ct.cancel();
    while let Some(finished) = tasks.join_next().await {
        if let Err(err) = finished {
            warn!(%err, "socket MCP session task failed during shutdown");
        }
    }
    result
}

/// Serves newline-delimited MCP JSON-RPC over a Unix domain socket (multi-client).
#[cfg(unix)]
pub async fn serve_unix(
    server: RomcpServer,
    socket_path: PathBuf,
    ct: CancellationToken,
) -> Result<()> {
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

    // Binding directly lets the OS detect every occupied path, including a live
    // socket. Never assume an existing entry is stale or ours to delete.
    let listener = UnixListener::bind(&socket_path).with_context(|| {
        format!(
            "failed to bind Unix socket at {} (choose an unused path or remove a confirmed stale socket)",
            socket_path.display()
        )
    })?;
    let identity = std::fs::symlink_metadata(&socket_path)?;
    info!(path = %socket_path.display(), "romcp Unix socket MCP transport listening");

    let result = serve_unix_listener(server, listener, ct).await;
    if let Err(err) = remove_bound_socket(&socket_path, &identity) {
        warn!(path = %socket_path.display(), %err, "could not clean up Unix socket");
    }
    result
}

#[cfg(unix)]
fn remove_bound_socket(path: &std::path::Path, bound: &std::fs::Metadata) -> io::Result<()> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    match std::fs::symlink_metadata(path) {
        Ok(current)
            if current.file_type().is_socket()
                && current.dev() == bound.dev()
                && current.ino() == bound.ino() =>
        {
            std::fs::remove_file(path)
        }
        Ok(_) => Ok(()), // The path no longer names our socket.
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// Runs the Unix socket accept loop on a pre-bound `UnixListener`.
#[cfg(unix)]
pub async fn serve_unix_listener(
    server: RomcpServer,
    listener: UnixListener,
    ct: CancellationToken,
) -> Result<()> {
    serve_sessions(server, ct, || listener.accept()).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::io::AsyncReadExt;
    use tokio::time::timeout;

    #[tokio::test]
    async fn cancelling_listener_releases_idle_connection() {
        let ct = CancellationToken::new();
        let token = ct.clone();
        let (mut client, stream) = tokio::io::duplex(1024);
        let (accepted, ready) = tokio::sync::oneshot::channel();
        let mut next = Some((stream, accepted));
        let server = RomcpServer::new().unwrap();
        let listener = tokio::spawn(async move {
            serve_sessions(server, token, || {
                let connection = next.take();
                async move {
                    if let Some((stream, accepted)) = connection {
                        accepted.send(()).unwrap();
                        Ok((stream, "in-memory client"))
                    } else {
                        std::future::pending().await
                    }
                }
            })
            .await
        });
        timeout(Duration::from_secs(2), ready)
            .await
            .unwrap()
            .unwrap();
        ct.cancel();
        timeout(Duration::from_secs(2), listener)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let mut buf = [0; 1];
        assert_eq!(
            timeout(Duration::from_secs(2), client.read(&mut buf))
                .await
                .unwrap()
                .unwrap(),
            0
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancelled_unix_listener_cleans_up_its_socket() {
        let ct = CancellationToken::new();
        ct.cancel(); // Bind, then exit at the first cancellation check.
        let path = std::env::temp_dir().join(format!("romcp-{}.sock", uuid::Uuid::new_v4()));
        serve_unix(RomcpServer::new().unwrap(), path.clone(), ct)
            .await
            .unwrap();
        assert!(!path.exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn second_unix_listener_leaves_existing_binding_in_place() {
        let path = std::env::temp_dir().join(format!("romcp-{}.sock", uuid::Uuid::new_v4()));
        let first = UnixListener::bind(&path).unwrap();
        let ct = CancellationToken::new();
        ct.cancel();
        let result = serve_unix(RomcpServer::new().unwrap(), path.clone(), ct).await;
        let client = timeout(
            Duration::from_secs(2),
            tokio::net::UnixStream::connect(&path),
        )
        .await;
        drop(first);
        std::fs::remove_file(&path).unwrap();
        assert!(result.is_err());
        client
            .unwrap()
            .expect("original socket should still be reachable");
    }
}
