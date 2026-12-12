use std::path::PathBuf;

use anyhow::Context;
use clap::Args;
use grafr_core::daemon::client::DaemonClient;
use grafr_core::scaffold::find_worktree_root;

#[derive(Debug, Args)]
pub struct McpArgs {
    /// Optional repository/worktree directory (defaults to current working directory)
    #[arg(long)]
    pub path: Option<PathBuf>,
}

pub fn run(args: McpArgs) -> anyhow::Result<()> {
    let start_dir = match args.path {
        Some(p) => p,
        None => std::env::current_dir().context("determine current working directory")?,
    };
    let worktree_root = find_worktree_root(&start_dir)?;
    let exe = std::env::current_exe().context("resolve current grafr binary path")?;

    let client = DaemonClient::for_worktree(&worktree_root);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("initialize tokio runtime for MCP stdio proxy")?;
    rt.block_on(client.proxy_mcp_stdio(&exe))?;
    Ok(())
}
