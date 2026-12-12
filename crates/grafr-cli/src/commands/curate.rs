use std::path::PathBuf;

use anyhow::Context;
use clap::{Args, Subcommand};
use grafr_core::daemon::client::DaemonClient;
use grafr_core::scaffold::find_worktree_root;
use grafr_semantic::backend::SemanticBackend;
use grafr_semantic::curate::{curate_merge, curate_promote, curate_reject};

#[derive(Debug, Args)]
pub struct CurateArgs {
    #[command(subcommand)]
    pub action: CurateAction,
}

#[derive(Debug, Subcommand)]
pub enum CurateAction {
    /// Promote Inferred (or re-verify Drifted) Domain Concepts and Semantic Bindings to Curated
    Promote {
        /// Concept slugs/IRIs, SemanticBinding IRIs, or CodeEntity IRIs to promote
        targets: Vec<String>,

        /// Promote all Inferred concepts and Inferred/Drifted bindings in the worktree
        #[arg(long)]
        all: bool,

        /// Optional repository/worktree directory (defaults to current working directory)
        #[arg(long)]
        path: Option<PathBuf>,

        /// Emit machine-readable JSON report
        #[arg(long)]
        json: bool,
    },

    /// Reject and remove noisy Inferred Domain Concepts or Semantic Bindings (protects Curated unless `--force`)
    Reject {
        /// Concept slugs/IRIs, SemanticBinding IRIs, or CodeEntity IRIs to reject
        targets: Vec<String>,

        /// Remove all Inferred bindings and unused Inferred concepts while preserving all Curated records
        #[arg(long)]
        all_inferred: bool,

        /// Explicitly authorize deleting Curated concepts or bindings
        #[arg(long)]
        force: bool,

        /// Optional repository/worktree directory (defaults to current working directory)
        #[arg(long)]
        path: Option<PathBuf>,

        /// Emit machine-readable JSON report
        #[arg(long)]
        json: bool,
    },

    /// Merge a duplicate source Domain Concept into a target Domain Concept, preserving SKOS synonyms
    Merge {
        /// Duplicate source Domain Concept slug or IRI to fold away
        source: String,

        /// Canonical target Domain Concept slug or IRI to merge into
        target: String,

        /// Optional repository/worktree directory (defaults to current working directory)
        #[arg(long)]
        path: Option<PathBuf>,

        /// Emit machine-readable JSON report
        #[arg(long)]
        json: bool,
    },
}

pub fn run(args: CurateArgs) -> anyhow::Result<()> {
    let exe = std::env::current_exe().context("resolve current grafr binary path")?;

    match args.action {
        CurateAction::Promote {
            targets,
            all,
            path,
            json,
        } => {
            let worktree_root = resolve_worktree(path)?;
            let client = DaemonClient::for_worktree(&worktree_root);
            let backend = SemanticBackend::Daemon {
                client: &client,
                daemon_exe: &exe,
            };
            let report = curate_promote(&worktree_root, &backend, &targets, all)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!(
                    "Promoted {} Domain Concept(s) and {} Semantic Binding(s) to curated",
                    report.promoted_concepts.len(),
                    report.promoted_bindings.len()
                );
            }
            Ok(())
        }
        CurateAction::Reject {
            targets,
            all_inferred,
            force,
            path,
            json,
        } => {
            let worktree_root = resolve_worktree(path)?;
            let client = DaemonClient::for_worktree(&worktree_root);
            let backend = SemanticBackend::Daemon {
                client: &client,
                daemon_exe: &exe,
            };
            let report = curate_reject(&worktree_root, &backend, &targets, all_inferred, force)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!(
                    "Rejected {} Domain Concept(s) and {} Semantic Binding(s)",
                    report.rejected_concepts.len(),
                    report.rejected_bindings.len()
                );
            }
            Ok(())
        }
        CurateAction::Merge {
            source,
            target,
            path,
            json,
        } => {
            let worktree_root = resolve_worktree(path)?;
            let client = DaemonClient::for_worktree(&worktree_root);
            let backend = SemanticBackend::Daemon {
                client: &client,
                daemon_exe: &exe,
            };
            let report = curate_merge(&worktree_root, &backend, &source, &target)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!(
                    "Merged {} -> {} ({} altLabel synonym(s) preserved, {} binding(s) rewritten)",
                    report.source_concept,
                    report.target_concept,
                    report.preserved_alt_labels.len(),
                    report.rewritten_bindings
                );
            }
            Ok(())
        }
    }
}

fn resolve_worktree(path: Option<PathBuf>) -> anyhow::Result<PathBuf> {
    let start_dir = match path {
        Some(p) => p,
        None => std::env::current_dir().context("determine current working directory")?,
    };
    Ok(find_worktree_root(&start_dir)?)
}
