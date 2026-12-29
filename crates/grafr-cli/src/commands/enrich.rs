use std::io::{IsTerminal, Write};
use std::path::PathBuf;

use anyhow::Context;
use clap::Args;
use grafr_core::adapters::{LlmProviderError, provider_env_var_name};
use grafr_core::daemon::client::DaemonClient;
use grafr_core::scaffold::find_worktree_root;
use grafr_kernel::enrichment_guard::{
    EnrichmentProviderKind, EnrichmentSurface, requires_cli_confirmation,
};
use grafr_semantic::backend::SemanticBackend;
use grafr_semantic::enrich::{EnrichOptions, run_enrichment};
use grafr_semantic::secrets::EnvAndKeyringSecretStore;

#[derive(Debug, Args)]
pub struct EnrichArgs {
    /// Estimate token and API spend upfront without invoking any LLM provider
    #[arg(long)]
    pub dry_run: bool,

    /// Skip interactive confirmation prompt for paid BYOK providers and local CLI agents
    #[arg(short = 'y', long)]
    pub yes: bool,

    /// Override LLM provider (`ollama`, `openai`, `anthropic`, `gemini`, `claude-cli`, `codex-cli`, `agy`, `opencode-cli`, `custom-cli`)
    #[arg(long)]
    pub provider: Option<String>,

    /// Override model identifier for semantic enrichment
    #[arg(long)]
    pub model: Option<String>,

    /// Override provider HTTP base URL (e.g. local Ollama host or proxy)
    #[arg(long)]
    pub endpoint: Option<String>,

    /// Invoke a custom local CLI command directly without a shell (implies `--provider custom-cli`; CLI-only)
    #[arg(long)]
    pub command: Option<String>,

    /// Scope enrichment to Code Entities within a repository-relative module/directory prefix
    #[arg(long, visible_alias = "scope")]
    pub module: Option<String>,

    /// Enrich only Code Entities whose Semantic Bindings are currently flagged as `drifted`
    #[arg(long)]
    pub drifted_only: bool,

    /// Allow `--drifted-only` to replace drifted curated bindings with fresh inferred proposals for re-curation
    #[arg(long)]
    pub refresh_curated: bool,

    /// Enrich only Code Entities that do not yet have any Semantic Binding
    #[arg(long)]
    pub unmapped_only: bool,

    /// Include test suites, fixtures, mocks, benchmarks, and example files during enrichment
    #[arg(long)]
    pub include_tests: bool,

    /// Force two-pass enrichment (Pass 1 induces a locked global capability tree before classifying batches)
    #[arg(long)]
    pub two_pass: bool,

    /// Maximum number of Code Entities per enrichment batch (defaults to 60)
    #[arg(long)]
    pub batch_size: Option<usize>,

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

    let provider_from_config = args.provider.is_none() && args.command.is_none();
    let options = EnrichOptions {
        provider_override: args.provider,
        model_override: args.model,
        endpoint_override: args.endpoint,
        cli_command: args.command,
        surface: EnrichmentSurface::Cli,
        module_prefix: args.module,
        drifted_only: args.drifted_only,
        refresh_curated: args.refresh_curated,
        unmapped_only: args.unmapped_only,
        include_tests: args.include_tests,
        two_pass: if args.two_pass { Some(true) } else { None },
        batch_size: args.batch_size,
        dry_run: args.dry_run,
    };

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("initialize tokio runtime for semantic enrichment")?;

    if !args.dry_run && !args.yes {
        let dry_options = EnrichOptions {
            dry_run: true,
            ..options.clone()
        };
        let estimate = rt.block_on(run_enrichment(
            &worktree_root,
            &backend,
            &dry_options,
            &secrets,
            None,
        ))?;

        let kind = EnrichmentProviderKind::parse(&estimate.provider);
        if kind.is_some_and(EnrichmentProviderKind::requires_api_key)
            && !estimate.credential_configured
        {
            let env_hint = provider_env_var_name(&estimate.provider).unwrap_or("API key");
            return Err(LlmProviderError::MissingCredentials {
                provider: format!(
                    "{} (set {env_hint} or store in OS keyring)",
                    estimate.provider
                ),
            }
            .into());
        }

        let needs_confirmation = kind.is_some_and(|k| {
            requires_cli_confirmation(
                k,
                is_local_endpoint(&estimate.endpoint),
                estimate.estimated_cost_usd,
            )
        });

        if needs_confirmation {
            if kind.is_some_and(EnrichmentProviderKind::is_cli_agent) {
                let source_note = if provider_from_config {
                    " (configured in .grafr/config.toml)"
                } else {
                    ""
                };
                if !std::io::stdin().is_terminal() {
                    anyhow::bail!(
                        "refusing local CLI-agent {} ({}) enrichment{} in non-interactive mode ({} entities, {} input + {} output = {} tokens); re-run with `--dry-run` to inspect or `--yes` to proceed",
                        estimate.provider,
                        estimate.endpoint,
                        source_note,
                        estimate.entities_count,
                        estimate.usage.input_tokens,
                        estimate.usage.output_tokens,
                        estimate.usage.total_tokens,
                    );
                }

                eprintln!(
                    "Local CLI-agent enrichment ({} / {}, target {}){}: {} entities, {} input + {} output = {} tokens",
                    estimate.provider,
                    estimate.model,
                    estimate.endpoint,
                    source_note,
                    estimate.entities_count,
                    estimate.usage.input_tokens,
                    estimate.usage.output_tokens,
                    estimate.usage.total_tokens,
                );
                eprint!(
                    "Proceed with local CLI-agent {} enrichment? [y/N]: ",
                    estimate.provider
                );
            } else {
                if !std::io::stdin().is_terminal() {
                    anyhow::bail!(
                        "refusing paid {} / {} enrichment in non-interactive mode ({} entities, {} input + {} output = {} tokens, estimated ${:.6} USD); re-run with `--dry-run` to inspect or `--yes` to proceed",
                        estimate.provider,
                        estimate.model,
                        estimate.entities_count,
                        estimate.usage.input_tokens,
                        estimate.usage.output_tokens,
                        estimate.usage.total_tokens,
                        estimate.estimated_cost_usd,
                    );
                }

                eprintln!(
                    "Estimated enrichment spend ({} / {}): {} entities, {} input + {} output = {} tokens, estimated cost ${:.6} USD",
                    estimate.provider,
                    estimate.model,
                    estimate.entities_count,
                    estimate.usage.input_tokens,
                    estimate.usage.output_tokens,
                    estimate.usage.total_tokens,
                    estimate.estimated_cost_usd,
                );
                eprint!(
                    "Proceed with paid {} enrichment? [y/N]: ",
                    estimate.provider
                );
            }
            std::io::stderr().flush()?;

            let mut reply = String::new();
            std::io::stdin()
                .read_line(&mut reply)
                .context("read confirmation response from stdin")?;
            let normalized = reply.trim().to_ascii_lowercase();
            if !matches!(normalized.as_str(), "y" | "yes") {
                anyhow::bail!(
                    "enrichment cancelled (re-run with `--dry-run` to inspect or `--yes` to skip prompt)"
                );
            }
        }
    }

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
        let batch_note = if report.batches_count > 1 {
            format!(" across {} batches", report.batches_count)
        } else {
            String::new()
        };
        let test_note = if report.skipped_test_entities > 0 {
            format!(
                ", skipped {} test/fixture entities",
                report.skipped_test_entities
            )
        } else {
            String::new()
        };
        let curated_note = if report.skipped_curated_entities > 0 {
            format!(
                ", skipped {} protected curated entities",
                report.skipped_curated_entities
            )
        } else {
            String::new()
        };
        println!(
            "Dry-run enrichment estimate ({} / {}): {} entities{batch_note}{test_note}{curated_note}, {} existing concepts, {} input + {} output = {} tokens, estimated cost ${:.6} USD",
            report.provider,
            report.model,
            report.entities_count,
            report.existing_concepts_count,
            report.usage.input_tokens,
            report.usage.output_tokens,
            report.usage.total_tokens,
            report.estimated_cost_usd
        );
        if options.drifted_only && report.entities_count == 0 && report.skipped_curated_entities > 0
        {
            println!(
                "All drifted entities are curated and protected. Run `grafr curate promote --all` to re-verify them as-is, or `grafr enrich --drifted-only --refresh-curated` to propose fresh inferred replacements."
            );
        }
    } else {
        let batch_note = if report.batches_count > 1 {
            format!(" across {} batches", report.batches_count)
        } else {
            String::new()
        };
        let test_note = if report.skipped_test_entities > 0 {
            format!(
                "; skipped {} test/fixture entities",
                report.skipped_test_entities
            )
        } else {
            String::new()
        };
        let curated_note = if report.skipped_curated_entities > 0 {
            format!(
                "; skipped {} protected curated entities",
                report.skipped_curated_entities
            )
        } else {
            String::new()
        };
        let dropped_note = if report.dropped_invalid_bindings > 0 {
            format!(
                "; dropped {} invalid bindings",
                report.dropped_invalid_bindings
            )
        } else {
            String::new()
        };
        let remaining_note = if report.unbound_entities_remaining > 0 {
            format!(
                "; {} unbound entities remaining (re-run with `--unmapped-only` to finish)",
                report.unbound_entities_remaining
            )
        } else {
            String::new()
        };
        println!(
            "Enriched {} entities{batch_note} via {} / {} (wrote {} inferred concepts, {} inferred bindings; protected {} curated concepts, {} curated bindings{test_note}{curated_note}{dropped_note}{remaining_note}; {} tokens, ${:.6} USD)",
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
        if options.drifted_only && report.entities_count == 0 && report.skipped_curated_entities > 0
        {
            println!(
                "All drifted entities are curated and protected. Run `grafr curate promote --all` to re-verify them as-is, or `grafr enrich --drifted-only --refresh-curated` to propose fresh inferred replacements."
            );
        }
    }
    Ok(())
}

fn is_local_endpoint(endpoint: &str) -> bool {
    let trimmed = endpoint.trim().to_ascii_lowercase();
    let host_port = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))
        .unwrap_or(&trimmed)
        .split('/')
        .next()
        .unwrap_or("");
    let host = if host_port.starts_with('[') {
        host_port
            .split(']')
            .next()
            .unwrap_or(host_port)
            .trim_start_matches('[')
    } else {
        host_port.split(':').next().unwrap_or(host_port)
    };
    matches!(host, "127.0.0.1" | "localhost" | "::1")
}
