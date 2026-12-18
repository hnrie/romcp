//! CLI preflight must validate configuration without starting a listener.
mod common;

use common::romcp_command;
use std::net::TcpListener;
use std::time::Duration;
use tokio::time::timeout;

#[tokio::test]
async fn check_config_validates_environment_without_opening_listener() {
    // Keep the port occupied for the entire test. A normal server startup here
    // could not succeed; preflight should not attempt to bind.
    let occupied = TcpListener::bind("127.0.0.1:0").expect("bind test port");
    let mut command = romcp_command();
    command
        .args(["--check-config", "--transport", "http"])
        .env("ROMCP_BIND", occupied.local_addr().unwrap().to_string())
        .env("ROMCP_ALLOWED_ORIGINS", "https://app.example.com");
    let valid = timeout(Duration::from_secs(10), command.output())
        .await
        .expect("preflight did not exit")
        .expect("run CLI config check");
    assert!(
        valid.status.success(),
        "{}",
        String::from_utf8_lossy(&valid.stderr)
    );
    assert!(
        valid.stdout.is_empty(),
        "preflight wrote to protocol stdout"
    );

    command.env("ROMCP_ALLOWED_ORIGINS", "https://app.example.com/path");
    let invalid = timeout(Duration::from_secs(10), command.output())
        .await
        .expect("invalid preflight did not exit")
        .expect("run CLI with invalid origin");
    assert!(!invalid.status.success());
    assert!(invalid.stdout.is_empty());
    let diagnostic = String::from_utf8_lossy(&invalid.stderr);
    assert!(diagnostic.contains("--allowed-origins"), "{diagnostic}");
}
