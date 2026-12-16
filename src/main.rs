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
//! - The instance fronted is `$CACCIA_SEARXNG_URL`, else the
//!   `searxng_url` key of the XDG config file
//!   (`$XDG_CONFIG_HOME/caccia/caccia.toml`, else
//!   `~/.config/caccia/caccia.toml`; `--config <path>` names a
//!   different file), defaulting to `http://127.0.0.1:8888` —
//!   the loopback, socket-activated SearXNG service. The instance is an access layer (upstream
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

/// The XDG config file's recognised keys. Unknown keys are
/// refused (a typo must not silently drop a setting).
#[derive(Debug, Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct FileConfig {
    searxng_url: Option<String>,
}

/// Where the config file lives: an explicit `--config` path
/// wins, else `$XDG_CONFIG_HOME/caccia/caccia.toml`, else
/// `~/.config/caccia/caccia.toml`.
fn config_path(explicit: Option<&str>) -> Option<std::path::PathBuf> {
    if let Some(path) = explicit {
        return Some(std::path::PathBuf::from(path));
    }
    let base = match std::env::var("XDG_CONFIG_HOME") {
        Ok(dir) if !dir.is_empty() => std::path::PathBuf::from(dir),
        _ => std::path::PathBuf::from(std::env::var("HOME").ok()?).join(".config"),
    };
    Some(base.join("caccia").join("caccia.toml"))
}

/// Load the config file when one exists. A missing file is not
/// an error (compiled-in defaults apply); a malformed file is.
fn load_file_config(explicit: Option<&str>) -> Result<FileConfig, String> {
    let Some(path) = config_path(explicit) else {
        return Ok(FileConfig::default());
    };
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(FileConfig::default());
        }
        Err(e) => return Err(format!("caccia: cannot read {}: {e}", path.display())),
    };
    toml::from_str(&text)
        .map_err(|e| format!("caccia: cannot parse {}: {e}", path.display()))
}

/// Precedence: `$CACCIA_SEARXNG_URL` > config file > default.
fn resolve_base_url(env: Option<String>, file: &FileConfig) -> String {
    env.filter(|v| !v.is_empty())
        .or_else(|| file.searxng_url.clone())
        .unwrap_or_else(|| caccia_core::DEFAULT_BASE_URL.to_string())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut config_arg: Option<String> = None;
    let mut rest: Vec<&String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--config" => {
                i += 1;
                match args.get(i) {
                    Some(value) => config_arg = Some(value.clone()),
                    None => {
                        eprintln!("caccia: --config needs a value");
                        return ExitCode::from(2);
                    }
                }
            }
            other if other.starts_with("--config=") => {
                config_arg = Some(other["--config=".len()..].to_string());
            }
            _ => rest.push(&args[i]),
        }
        i += 1;
    }
    for arg in &rest {
        eprintln!("caccia: ignoring unknown argument {arg:?}");
    }
    let file_config = match load_file_config(config_arg.as_deref()) {
        Ok(cfg) => cfg,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let base = resolve_base_url(std::env::var("CACCIA_SEARXNG_URL").ok(), &file_config);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn precedence_env_over_file_over_default() {
        let file = FileConfig { searxng_url: Some("http://file:1".into()) };
        assert_eq!(resolve_base_url(Some("http://env:2".into()), &file), "http://env:2");
        assert_eq!(resolve_base_url(None, &file), "http://file:1");
        assert_eq!(resolve_base_url(Some(String::new()), &file), "http://file:1");
        let empty = FileConfig::default();
        assert_eq!(resolve_base_url(None, &empty), caccia_core::DEFAULT_BASE_URL);
    }

    #[test]
    fn file_config_parses_and_refuses_unknown_keys() {
        let cfg: FileConfig = toml::from_str("searxng_url = \"http://x:9\"\n").expect("parse");
        assert_eq!(cfg.searxng_url.as_deref(), Some("http://x:9"));
        assert!(toml::from_str::<FileConfig>("bogus = 1\n").is_err());
    }
}
