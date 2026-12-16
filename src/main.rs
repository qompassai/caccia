//! caccia — MCP face for a local SearXNG instance (stdio).
//!
//! Modern era only (2026-07-28) on rmcp: sessions open with
//! `server/discover`; the era guard (see `guard`) refuses a
//! legacy `initialize` at the stdio front door with the typed
//! `-32022` error.
//!
//! Usage:
//! - `caccia` — the MCP server (unknown arguments are warned
//!   about and ignored).
//! - The instance fronted is `$CACCIA_SEARXNG_URL`, defaulting
//!   to `http://127.0.0.1:8888` — the loopback, socket-activated
//!   SearXNG service. The instance is an access layer (upstream
//!   SearXNG run unmodified under its AGPL terms), never an
//!   index: caccia holds no index of its own.

#![forbid(unsafe_code)]

use std::process::ExitCode;
use std::sync::Arc;

use caccia::{guard, server};
use caccia_core::Client;
use rmcp::ServiceExt;
use rmcp::transport::async_rw::AsyncRwTransport;
use tokio::sync::Mutex;

/// Duplex buffer between the era guard and the SDK service.
const DUPLEX_BUFFER_BYTES: usize = 1024 * 1024;

async fn run(client: Client) -> std::io::Result<()> {
    let (client_side, server_side) = tokio::io::duplex(DUPLEX_BUFFER_BYTES);
    let (server_read, server_write) = tokio::io::split(server_side);
    let (client_read, client_write) = tokio::io::split(client_side);
    let stdout: guard::SharedStdout = Arc::new(Mutex::new(tokio::io::stdout()));

    let handler = server::CacciaServer::new(client);
    let serve = tokio::spawn(async move {
        let transport = AsyncRwTransport::new_server(server_read, server_write);
        match handler.serve(transport).await {
            Ok(running) => running
                .waiting()
                .await
                .map(|_| ())
                .map_err(|e| std::io::Error::other(e.to_string())),
            // The client closed before selecting a lifecycle (a
            // probe, a spawn check): bare EOF is a clean end.
            Err(rmcp::service::ServerInitializeError::ConnectionClosed(_)) => Ok(()),
            Err(e) => Err(std::io::Error::other(e.to_string())),
        }
    });
    let mut pump = tokio::spawn(guard::pump(client_read, Arc::clone(&stdout)));

    let guard_result = guard::run(tokio::io::stdin(), client_write, stdout).await;
    let serve_result = match serve.await {
        Ok(result) => result,
        Err(e) => Err(std::io::Error::other(e.to_string())),
    };
    if tokio::time::timeout(std::time::Duration::from_secs(2), &mut pump)
        .await
        .is_err()
    {
        pump.abort();
    }
    guard_result.and(serve_result)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    for arg in &args {
        eprintln!("caccia: ignoring unknown argument {arg:?}");
    }
    let base = std::env::var("CACCIA_SEARXNG_URL")
        .unwrap_or_else(|_| caccia_core::DEFAULT_BASE_URL.to_string());
    let client = match Client::from_base_url(&base) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("caccia: {}: {}", e.code(), e.message());
            return ExitCode::FAILURE;
        }
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("caccia: runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(run(client)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("caccia: {e}");
            ExitCode::FAILURE
        }
    }
}
