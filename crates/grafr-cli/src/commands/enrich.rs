use std::path::PathBuf;

use anyhow::Context;
use clap::Args;
use grafr_core::daemon::client::DaemonClient;
use grafr_core::scaffold::find_worktree_root;
use grafr_semantic::backend::SemanticBackend;
use grafr_semantic::enrich::{EnrichOptions, run_enrichment};
use grafr_semantic::secrets::EnvAndKeyringSecretStore;

#[derive(Debug, Args)]
pub struct EnrichArgs {
    /// Estimate token and API spend upfront without invoking any LLM provider
    #[arg(long)]
    pub dry_run: bool,

    /// Override LLM provider (`ollama`, `openai`, `anthropic`, `gemini`)
    #[arg(long)]
    pub provider: Option<String>,

    /// Override model identifier for semantic enrichment
    #[arg(long)]
    pub model: Option<String>,

    /// Override provider HTTP base URL (e.g. local Ollama host or proxy)
    #[arg(long)]
    pub endpoint: Option<String>,

    /// Scope enrichment to Code Entities within a repository-relative module/directory prefix
    #[arg(long, visible_alias = "scope")]
    pub module: Option<String>,

    /// Enrich only Code Entities whose Semantic Bindings are currently flagged as `drifted`
    #[arg(long)]
    pub drifted_only: bool,

    /// Optional repository/worktree directory (defaults to current working directory)
    #[arg(long)]
    pub path: Option<PathBuf>,

    /// Emit machine-readable JSON report
    #[arg(long)]
    pub json: bool,
}

pub fn run(args: EnrichArgs) -> anyhow::Result<()> {
    let start_dir = match args.path {
        Some(p) => p,
        None => std::env::current_dir().context("determine current working directory")?,
    };
    let worktree_root = find_worktree_root(&start_dir)?;
    let exe = std::env::current_exe().context("resolve current grafr binary path")?;
    let client = DaemonClient::for_worktree(&worktree_root);
    let backend = SemanticBackend::Daemon {
        client: &client,
        daemon_exe: &exe,
    };
    let secrets = EnvAndKeyringSecretStore::default_os();

    let options = EnrichOptions {
        provider_override: args.provider,
        model_override: args.model,
        endpoint_override: args.endpoint,
        module_prefix: args.module,
        drifted_only: args.drifted_only,
        dry_run: args.dry_run,
    };

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("initialize tokio runtime for semantic enrichment")?;
    let report = rt.block_on(run_enrichment(
        &worktree_root,
        &backend,
        &options,
        &secrets,
        None,
    ))?;

    if args.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else if report.dry_run {
        println!(
            "Dry-run enrichment estimate ({} / {}): {} entities, {} existing concepts, {} input + {} output = {} tokens, estimated cost ${:.6} USD",
            report.provider,
            report.model,
            report.entities_count,
            report.existing_concepts_count,
            report.usage.input_tokens,
            report.usage.output_tokens,
            report.usage.total_tokens,
            report.estimated_cost_usd
        );
    } else {
        println!(
            "Enriched {} entities via {} / {} (wrote {} inferred concepts, {} inferred bindings; protected {} curated concepts, {} curated bindings; {} tokens, ${:.6} USD)",
            report.entities_count,
            report.provider,
            report.model,
            report.proposed_concepts_written,
            report.proposed_bindings_written,
            report.skipped_curated_concepts,
            report.skipped_curated_bindings,
            report.usage.total_tokens,
            report.estimated_cost_usd
        );
    }
    Ok(())
}
