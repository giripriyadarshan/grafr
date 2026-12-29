pub mod curate;
pub mod daemon;
pub mod enrich;
pub mod export;
pub mod index;
pub mod init;
pub mod mcp;
pub mod merge_driver;
pub mod plan;
pub mod query;
pub mod secret;
pub mod serve;
pub mod shapes;
pub mod sparql;
pub mod trust;
pub mod verify;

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

    /// Built-in 3-way W3C RDF 1.1 semantic Git merge driver (`%O %A %B [%P]`)
    MergeDriver(merge_driver::MergeDriverArgs),

    /// Run Governance Artifact integrity, SHACL Semantic Gate, and trusted Behavioral Gate checks
    Verify(verify::VerifyArgs),

    /// Manage per-repository human trust confirmation for Behavioral Gate command execution
    Trust(trust::TrustArgs),

    /// Manage BYOK LLM provider credentials in the OS keyring and inspect credential status
    Secret(secret::SecretArgs),

    /// List SHACL Architectural Invariants or install built-in zero-blank-identifier shape templates
    Shapes(shapes::ShapesArgs),

    /// Estimate cost or run governed BYOK, local Ollama, or CLI-only agent Domain Concept & Semantic Binding enrichment
    Enrich(enrich::EnrichArgs),

    /// Promote Inferred proposals to Curated, reject noisy records, or merge duplicate Domain Concepts
    Curate(curate::CurateArgs),

    /// Author, inspect, bind, or complete ephemeral Change Plans in `.grafr/desired.trig`
    Plan(plan::PlanArgs),

    /// Launch or attach to the localhost-hardened Visual Graph Studio & `/api/v1` control-plane server
    Serve(serve::ServeArgs),

    /// Export offline Manager Portal HTML bundles, Mermaid/SVG C4 diagrams, or Markdown Architecture Dossiers
    Export(export::ExportArgs),

    /// Start an MCP `stdio` proxy session connected to the per-worktree background daemon
    Mcp(mcp::McpArgs),
}

pub fn dispatch(cli: Cli) -> anyhow::Result<()> {
    match cli.command {
        Commands::Init(args) => init::run(args),
        Commands::Index(args) => index::run(args),
        Commands::Query(args) => query::run(args),
        Commands::Sparql(args) => sparql::run(args),
        Commands::Daemon(args) => daemon::run(args),
        Commands::MergeDriver(args) => merge_driver::run(args),
        Commands::Verify(args) => verify::run(args),
        Commands::Trust(args) => trust::run(args),
        Commands::Secret(args) => secret::run(args),
        Commands::Shapes(args) => shapes::run(args),
        Commands::Enrich(args) => enrich::run(args),
        Commands::Curate(args) => curate::run(args),
        Commands::Plan(args) => plan::run(args),
        Commands::Serve(args) => serve::run(args),
        Commands::Export(args) => export::run(args),
        Commands::Mcp(args) => mcp::run(args),
    }
}
