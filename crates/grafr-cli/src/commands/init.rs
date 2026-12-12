use std::path::PathBuf;

use anyhow::Context;
use clap::Args;
use grafr_core::daemon::client::DaemonClient;
use grafr_core::daemon::protocol::{IpcPayload, IpcRequest};
use grafr_core::scaffold::{find_worktree_root, scaffold_worktree};

#[derive(Debug, Args)]
pub struct InitArgs {
    /// Optional repository/worktree directory (defaults to current working directory)
    #[arg(long)]
    pub path: Option<PathBuf>,

    /// Emit machine-readable JSON initialization report
    #[arg(long)]
    pub json: bool,
}

pub fn run(args: InitArgs) -> anyhow::Result<()> {
    let start_dir = match args.path {
        Some(p) => p,
        None => std::env::current_dir().context("determine current working directory")?,
    };
    let worktree_root = find_worktree_root(&start_dir)?;
    let report = scaffold_worktree(&worktree_root)?;

    let exe = std::env::current_exe().context("resolve current grafr binary path")?;
    let client = DaemonClient::for_worktree(&report.worktree_root);
    let summary = match client.send_or_spawn(&exe, IpcRequest::IndexWorktree)? {
        IpcPayload::WorktreeIndexed(summary) => summary,
        _ => anyhow::bail!("unexpected response from worktree daemon during initialization"),
    };

    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "worktree": report.worktree_root,
                "grafr_dir": report.grafr_dir,
                "graphs": summary.graphs,
                "index": summary,
            }))?
        );
    } else {
        println!(
            "Initialized Grafr in {} (ontology={} quads, actual={} quads across {} files)",
            report.grafr_dir.display(),
            summary.graphs.ontology,
            summary.graphs.actual,
            summary.files_indexed
        );
    }
    Ok(())
}
