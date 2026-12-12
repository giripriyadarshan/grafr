use std::path::PathBuf;

use anyhow::Context;
use clap::{Args, Subcommand};
use grafr_core::daemon::client::DaemonClient;
use grafr_core::daemon::protocol::{IpcPayload, IpcRequest};
use grafr_core::scaffold::find_worktree_root;

#[derive(Debug, Args)]
pub struct SparqlArgs {
    #[command(subcommand)]
    pub action: SparqlAction,
}

#[derive(Debug, Subcommand)]
pub enum SparqlAction {
    /// Execute a confirmed write-through SPARQL 1.1 Update against vocabulary, semantic, or desired graphs
    Update {
        /// Require explicit human/caller confirmation before mutating canonical RDF files
        #[arg(long)]
        confirm: bool,

        /// SPARQL 1.1 Update string
        update: String,

        /// Optional repository/worktree directory (defaults to current working directory)
        #[arg(long)]
        path: Option<PathBuf>,
    },
}

pub fn run(args: SparqlArgs) -> anyhow::Result<()> {
    match args.action {
        SparqlAction::Update {
            confirm,
            update,
            path,
        } => {
            if !confirm {
                anyhow::bail!("SPARQL update requires explicit `--confirm` flag");
            }
            let start_dir = match path {
                Some(p) => p,
                None => std::env::current_dir().context("determine current working directory")?,
            };
            let worktree_root = find_worktree_root(&start_dir)?;
            let exe = std::env::current_exe().context("resolve current grafr binary path")?;

            let client = DaemonClient::for_worktree(&worktree_root);
            match client.send_or_spawn(&exe, IpcRequest::UpdateSparql { update })? {
                IpcPayload::UpdateApplied { graphs } => {
                    println!(
                        "Update applied (vocabulary={}, semantic={}, desired={})",
                        graphs.vocabulary, graphs.semantic, graphs.desired
                    );
                    Ok(())
                }
                _ => anyhow::bail!("unexpected response from worktree daemon for update"),
            }
        }
    }
}
