pub mod daemon;
pub mod index;
pub mod init;
pub mod query;
pub mod sparql;

use clap::{Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(
    name = "grafr",
    version,
    about = "Local-first semantic codebase graph and architectural control plane"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Initialize Grafr canonical RDF artifacts and per-worktree daemon in a Git repository
    Init(init::InitArgs),

    /// Run two-pass polyglot structural extraction and Tier-2 materialization into graph:actual
    Index(index::IndexArgs),

    /// Execute a read-only SPARQL 1.1 query across the five Named Graphs via the worktree daemon
    Query(query::QueryArgs),

    /// Execute confirmed write-through SPARQL operations against governed canonical graphs
    Sparql(sparql::SparqlArgs),

    /// Inspect or stop the isolated per-worktree background daemon
    Daemon(daemon::DaemonArgs),
}

pub fn dispatch(cli: Cli) -> anyhow::Result<()> {
    match cli.command {
        Commands::Init(args) => init::run(args),
        Commands::Index(args) => index::run(args),
        Commands::Query(args) => query::run(args),
        Commands::Sparql(args) => sparql::run(args),
        Commands::Daemon(args) => daemon::run(args),
    }
}
