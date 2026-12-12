use std::path::PathBuf;

use anyhow::Context;
use clap::{Args, ValueEnum};
use grafr_core::daemon::client::DaemonClient;
use grafr_core::daemon::protocol::{IpcPayload, IpcRequest};
use grafr_core::scaffold::find_worktree_root;
use grafr_core::store::SparqlOutputFormat;

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliQueryFormat {
    Table,
    Json,
    Turtle,
}

#[derive(Debug, Args)]
pub struct QueryArgs {
    /// Read-only SPARQL 1.1 query string (SELECT, ASK, CONSTRUCT, or DESCRIBE)
    pub query: String,

    /// Output serialization format
    #[arg(long, value_enum, default_value_t = CliQueryFormat::Table)]
    pub format: CliQueryFormat,

    /// Shorthand for `--format json`
    #[arg(long)]
    pub json: bool,

    /// Optional repository/worktree directory (defaults to current working directory)
    #[arg(long)]
    pub path: Option<PathBuf>,
}

pub fn run(args: QueryArgs) -> anyhow::Result<()> {
    let start_dir = match args.path {
        Some(p) => p,
        None => std::env::current_dir().context("determine current working directory")?,
    };
    let worktree_root = find_worktree_root(&start_dir)?;
    let exe = std::env::current_exe().context("resolve current grafr binary path")?;

    let format = if args.json {
        SparqlOutputFormat::Json
    } else {
        match args.format {
            CliQueryFormat::Table => SparqlOutputFormat::Table,
            CliQueryFormat::Json => SparqlOutputFormat::Json,
            CliQueryFormat::Turtle => SparqlOutputFormat::Turtle,
        }
    };

    let client = DaemonClient::for_worktree(&worktree_root);
    match client.send_or_spawn(
        &exe,
        IpcRequest::QuerySparql {
            query: args.query,
            format,
        },
    )? {
        IpcPayload::QueryOutput { output } => {
            print!("{output}");
            Ok(())
        }
        _ => anyhow::bail!("unexpected response from worktree daemon for query"),
    }
}
