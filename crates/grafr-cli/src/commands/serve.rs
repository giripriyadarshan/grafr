use std::fs;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Context;
use clap::Args;
use grafr_core::daemon::client::DaemonClient;
use grafr_core::daemon::protocol::{DaemonMetadata, IpcPayload, IpcRequest};
use grafr_core::daemon::server::{DaemonServerOptions, run_worktree_daemon_with_options};
use grafr_core::scaffold::{find_worktree_root, scaffold_worktree};
use grafr_mcp::make_mcp_stdio_handler;
use grafr_semantic::SemanticIndexer;
use grafr_server::make_http_router_factory;
use serde::Serialize;

#[derive(Debug, Args)]
pub struct ServeArgs {
    /// Preferred loopback port on `127.0.0.1` (falls back automatically if occupied)
    #[arg(long)]
    pub port: Option<u16>,

    /// Do not attempt to open the system web browser automatically
    #[arg(long)]
    pub no_open: bool,

    /// Run the control-plane HTTP/WebSocket/MCP server in the foreground until interrupted
    #[arg(long)]
    pub foreground: bool,

    /// Emit machine-readable JSON launch descriptor (`url`, `port`, `pid`, `worktree`)
    #[arg(long)]
    pub json: bool,

    /// Optional repository/worktree directory (defaults to current working directory)
    #[arg(long)]
    pub path: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ServeLaunchReport {
    pub url: String,
    pub base_url: String,
    pub ws_url: String,
    pub mcp_url: String,
    pub port: u16,
    pub pid: u32,
    pub worktree: PathBuf,
}

pub fn run(args: ServeArgs) -> anyhow::Result<()> {
    let start_dir = match args.path {
        Some(p) => p,
        None => std::env::current_dir().context("determine current working directory")?,
    };
    let worktree_root = find_worktree_root(&start_dir)?;
    if !worktree_root.join(".grafr/ontology.ttl").is_file() {
        scaffold_worktree(&worktree_root)?;
    }

    let client = DaemonClient::for_worktree(&worktree_root);

    if args.foreground {
        // Stop any background daemon first so foreground server can acquire `.grafr/daemon.lock` & RocksDB cleanly.
        let _ = client.stop_no_spawn();
        if let Some(p) = args.port {
            // SAFETY: single-threaded CLI startup prior to spawning Tokio runtime worker threads.
            unsafe {
                std::env::set_var("GRAFR_PREFERRED_PORT", p.to_string());
            }
        }

        let metadata_path = client.metadata_path();
        let wt_for_printer = worktree_root.clone();
        let json_mode = args.json;
        let no_open = args.no_open;
        thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(10);
            while Instant::now() < deadline {
                if let Ok(raw) = fs::read_to_string(&metadata_path)
                    && let Ok(meta) = serde_json::from_str::<DaemonMetadata>(&raw)
                    && meta.pid == std::process::id()
                {
                    let report = build_launch_report(&wt_for_printer, &meta);
                    let _ = print_and_maybe_open(&report, json_mode, no_open);
                    break;
                }
                thread::sleep(Duration::from_millis(15));
            }
        });

        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .context("initialize tokio runtime for foreground grafr serve")?;
        let options = DaemonServerOptions {
            indexer: Arc::new(SemanticIndexer::new()),
            http_router_factory: Some(make_http_router_factory()),
            mcp_stdio_handler: Some(make_mcp_stdio_handler()),
        };
        rt.block_on(async move {
            tokio::select! {
                res = run_worktree_daemon_with_options(&worktree_root, options) => res,
                _ = tokio::signal::ctrl_c() => Ok(()),
            }
        })?;
        return Ok(());
    }

    // Background daemon mode: if `--port` was explicitly requested and differs from a running daemon,
    // restart the background daemon with `GRAFR_PREFERRED_PORT`.
    if let Some(requested_port) = args.port {
        if let Ok(st) = client.status_no_spawn()
            && st.running
            && st.port != Some(requested_port)
        {
            let _ = client.stop_no_spawn();
        }
        // SAFETY: single-threaded CLI process before spawning detached child daemon.
        unsafe {
            std::env::set_var("GRAFR_PREFERRED_PORT", requested_port.to_string());
        }
    }

    let exe = std::env::current_exe().context("resolve current grafr binary path")?;
    match client.send_or_spawn(&exe, IpcRequest::Status)? {
        IpcPayload::DaemonStatus(_) => {}
        _ => anyhow::bail!("unexpected IPC response probing worktree daemon"),
    }

    let meta_raw = fs::read_to_string(client.metadata_path())
        .context("read .grafr/daemon.json after starting worktree daemon")?;
    let meta: DaemonMetadata =
        serde_json::from_str(&meta_raw).context("parse .grafr/daemon.json metadata")?;

    let report = build_launch_report(&worktree_root, &meta);
    print_and_maybe_open(&report, args.json, args.no_open)?;
    Ok(())
}

fn build_launch_report(worktree_root: &Path, meta: &DaemonMetadata) -> ServeLaunchReport {
    let port = meta.port;
    let base_url = format!("http://127.0.0.1:{port}");
    ServeLaunchReport {
        url: format!("{base_url}/#token={}", meta.token),
        base_url,
        ws_url: format!("ws://127.0.0.1:{port}/api/v1/events"),
        mcp_url: format!("http://127.0.0.1:{port}/mcp"),
        port,
        pid: meta.pid,
        worktree: worktree_root.to_path_buf(),
    }
}

fn print_and_maybe_open(
    report: &ServeLaunchReport,
    json: bool,
    no_open: bool,
) -> anyhow::Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(report)?);
    } else {
        println!(
            "Grafr Visual Graph Studio listening on {} (pid={})\nLaunch URL: {}",
            report.base_url, report.pid, report.url
        );
    }

    if !no_open && !json && std::io::stdout().is_terminal() {
        try_open_browser_nonblocking(&report.url);
    }
    Ok(())
}

fn try_open_browser_nonblocking(url: &str) {
    let has_gui =
        std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some();
    if cfg!(target_os = "linux") && !has_gui {
        return;
    }

    #[cfg(windows)]
    let mut cmd = {
        let mut c = Command::new("cmd");
        c.args(["/C", "start", "", url]);
        c
    };

    #[cfg(not(windows))]
    let mut cmd = {
        let opener = if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        };
        let mut c = Command::new(opener);
        c.arg(url);
        c
    };

    let _ = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}
