use std::path::PathBuf;

use anyhow::Context;
use clap::Args;
use grafr_core::daemon::client::DaemonClient;
use grafr_core::daemon::protocol::{IpcPayload, IpcRequest};
use grafr_core::scaffold::find_worktree_root;

#[derive(Debug, Args)]
pub struct IndexArgs {
    /// Optional repository/worktree directory (defaults to current working directory)
    #[arg(long)]
    pub path: Option<PathBuf>,

    /// Emit machine-readable JSON indexing report
    #[arg(long)]
    pub json: bool,
}

pub fn run(args: IndexArgs) -> anyhow::Result<()> {
    let start_dir = match args.path {
        Some(p) => p,
        None => std::env::current_dir().context("determine current working directory")?,
    };
    let worktree_root = find_worktree_root(&start_dir)?;
    let exe = std::env::current_exe().context("resolve current grafr binary path")?;
    let client = DaemonClient::for_worktree(&worktree_root);

    let summary = match client.send_or_spawn(&exe, IpcRequest::IndexWorktree)? {
        IpcPayload::WorktreeIndexed(summary) => summary,
        _ => anyhow::bail!("unexpected response from worktree daemon during indexing"),
    };

    if args.json {
        println!("{}", serde_json::to_string_pretty(&summary)?);
    } else {
        println!(
            "Indexed {} files ({} entities, {} external symbols, {} resolved relations, {} heuristic relations, actual={} quads)",
            summary.files_indexed,
            summary.entities_extracted,
            summary.external_symbols,
            summary.relations_resolved,
            summary.relations_heuristic,
            summary.graphs.actual
        );
    }
    Ok(())
}
