use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Context;
use clap::{Args, Subcommand};
use grafr_core::daemon::client::DaemonClient;
use grafr_core::daemon::server::run_worktree_daemon_with_indexer;
use grafr_core::scaffold::find_worktree_root;
use grafr_semantic::SemanticIndexer;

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
                println!("Grafr daemon already stopped for {}", worktree_root.display());
            }
            Ok(())
        }
        DaemonAction::Run { worktree } => {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .context("initialize tokio runtime for worktree daemon")?;
            let indexer = Arc::new(SemanticIndexer::new());
            rt.block_on(run_worktree_daemon_with_indexer(&worktree, indexer))?;
            Ok(())
        }
    }
}
