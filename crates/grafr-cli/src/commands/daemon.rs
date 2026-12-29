use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use clap::{Args, Subcommand};
use grafr_core::daemon::client::DaemonClient;
use grafr_core::daemon::protocol::DaemonMetadata;
use grafr_core::daemon::server::{DaemonServerOptions, run_worktree_daemon_with_options};
use grafr_core::scaffold::find_worktree_root;
use grafr_mcp::make_mcp_stdio_handler;
use grafr_semantic::SemanticIndexer;
use grafr_server::make_http_router_factory;

#[derive(Debug, Args)]
pub struct DaemonArgs {
    #[command(subcommand)]
    pub action: DaemonAction,
}

#[derive(Debug, Subcommand)]
pub enum DaemonAction {
    /// Inspect status of the per-worktree background daemon over `.grafr/daemon.sock`
    Status {
        /// Emit machine-readable JSON status
        #[arg(long)]
        json: bool,

        /// Optional repository/worktree directory (defaults to current working directory)
        #[arg(long)]
        path: Option<PathBuf>,
    },

    /// Gracefully stop the per-worktree background daemon over `.grafr/daemon.sock`
    Stop {
        /// Optional repository/worktree directory (defaults to current working directory)
        #[arg(long)]
        path: Option<PathBuf>,
    },

    /// Internal background daemon entrypoint spawned per worktree
    #[command(hide = true)]
    Run {
        #[arg(long)]
        worktree: PathBuf,
    },
}

pub fn run(args: DaemonArgs) -> anyhow::Result<()> {
    match args.action {
        DaemonAction::Status { json, path } => {
            let start_dir = match path {
                Some(p) => p,
                None => std::env::current_dir().context("determine current working directory")?,
            };
            let worktree_root = find_worktree_root(&start_dir)?;
            let client = DaemonClient::for_worktree(&worktree_root);
            let report = client.status_no_spawn()?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else if report.running {
                println!(
                    "running (pid={}, port={}, socket={})",
                    report.pid.unwrap_or_default(),
                    report.port.unwrap_or_default(),
                    report.socket.display()
                );
            } else {
                println!("stopped ({})", report.worktree.display());
            }
            Ok(())
        }
        DaemonAction::Stop { path } => {
            let start_dir = match path {
                Some(p) => p,
                None => std::env::current_dir().context("determine current working directory")?,
            };
            let worktree_root = find_worktree_root(&start_dir)?;
            let client = DaemonClient::for_worktree(&worktree_root);
            let was_running = client.stop_no_spawn()?;
            if was_running {
                println!("Stopped Grafr daemon for {}", worktree_root.display());
            } else {
                println!(
                    "Grafr daemon already stopped for {}",
                    worktree_root.display()
                );
            }
            Ok(())
        }
        DaemonAction::Run { worktree } => {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .context("initialize tokio runtime for worktree daemon")?;
            let options = DaemonServerOptions {
                indexer: Arc::new(SemanticIndexer::new()),
                http_router_factory: Some(make_http_router_factory()),
                mcp_stdio_handler: Some(make_mcp_stdio_handler()),
            };
            rt.block_on(run_worktree_daemon_with_options(&worktree, options))?;
            Ok(())
        }
    }
}

pub(crate) fn fetch_daemon_http(
    metadata_path: &Path,
    path_and_query: &str,
) -> anyhow::Result<Vec<u8>> {
    let meta_raw = fs::read_to_string(metadata_path)
        .with_context(|| format!("read daemon metadata {}", metadata_path.display()))?;
    let meta: DaemonMetadata =
        serde_json::from_str(&meta_raw).context("parse .grafr/daemon.json")?;
    if meta.port == 0 {
        anyhow::bail!("daemon HTTP port is not bound");
    }

    let mut stream = TcpStream::connect(("127.0.0.1", meta.port))
        .with_context(|| format!("connect to daemon HTTP 127.0.0.1:{}", meta.port))?;
    stream.set_read_timeout(Some(Duration::from_secs(60)))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;

    let req = format!(
        "GET {path_and_query} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {}\r\nConnection: close\r\n\r\n",
        meta.port, meta.token
    );
    stream.write_all(req.as_bytes())?;
    stream.flush()?;

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw)?;

    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| anyhow::anyhow!("malformed HTTP response from daemon"))?;
    let header_bytes = &raw[..split];
    let body_bytes = &raw[split + 4..];

    let header_str = String::from_utf8_lossy(header_bytes);
    let status_line = header_str.lines().next().unwrap_or("");
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| anyhow::anyhow!("invalid HTTP status line: {status_line}"))?;

    let is_chunked = header_str.lines().any(|line| {
        let lower = line.to_ascii_lowercase();
        lower.starts_with("transfer-encoding:") && lower.contains("chunked")
    });

    let decoded = if is_chunked {
        decode_http_chunked(body_bytes)?
    } else {
        body_bytes.to_vec()
    };

    if !(200..300).contains(&status_code) {
        let err_msg = String::from_utf8_lossy(&decoded);
        anyhow::bail!("daemon HTTP {status_code}: {err_msg}");
    }

    Ok(decoded)
}

fn decode_http_chunked(mut bytes: &[u8]) -> anyhow::Result<Vec<u8>> {
    let mut out = Vec::new();
    while let Some(crlf) = bytes.windows(2).position(|w| w == b"\r\n") {
        let size_line = std::str::from_utf8(&bytes[..crlf]).unwrap_or("");
        let hex_part = size_line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(hex_part, 16)
            .with_context(|| format!("invalid HTTP chunk size '{hex_part}'"))?;
        bytes = &bytes[crlf + 2..];
        if size == 0 {
            break;
        }
        if bytes.len() < size {
            anyhow::bail!("truncated HTTP chunked response");
        }
        out.extend_from_slice(&bytes[..size]);
        bytes = &bytes[size..];
        if bytes.starts_with(b"\r\n") {
            bytes = &bytes[2..];
        }
    }
    Ok(out)
}
