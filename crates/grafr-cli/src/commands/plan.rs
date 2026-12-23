use std::path::PathBuf;

use anyhow::Context;
use clap::{Args, Subcommand};
use grafr_core::daemon::client::DaemonClient;
use grafr_core::scaffold::find_worktree_root;
use grafr_verify::plan::{
    AddedPlanOperationReport, ForbidRelationSpec, IntentSpecInput, PlanBackend, RequireEntitySpec,
    RequireRelationSpec, add_forbid_relation, add_intent_spec, add_require_entity,
    add_require_relation, bind_change_operation, complete_change_plan, evaluate_change_plan,
    remove_change_operation,
};

#[derive(Debug, Args)]
pub struct PlanArgs {
    #[command(subcommand)]
    pub action: PlanAction,
}

#[derive(Debug, Subcommand)]
pub enum PlanAction {
    /// Add a typed ChangeOperation (`require-entity`, `require-relation`, `forbid-relation`, `intent-spec`) to `.grafr/desired.trig`
    Add {
        #[command(subcommand)]
        operation: AddPlanOperation,
    },

    /// Bind a `gr:RequireEntity` operation IRI to its concrete realized `CodeEntity` IRI (`gr:realizedBy`)
    Bind {
        /// Existing `gr:RequireEntity` operation IRI in `urn:grafr:graph:desired`
        #[arg(long, visible_alias = "op")]
        operation: String,

        /// Concrete `CodeEntity` IRI realized in repository source code (`urn:grafr:entity:...`)
        #[arg(long, visible_aliases = ["realized-by", "target"])]
        entity: String,

        /// Optional repository/worktree directory (defaults to current working directory)
        #[arg(long)]
        path: Option<PathBuf>,

        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },

    /// Remove a single ChangeOperation IRI from `.grafr/desired.trig`
    Remove {
        /// ChangeOperation IRI to remove from `urn:grafr:graph:desired`
        operation: String,

        /// Optional repository/worktree directory (defaults to current working directory)
        #[arg(long)]
        path: Option<PathBuf>,

        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },

    /// Evaluate `urn:grafr:graph:desired` against `urn:grafr:graph:actual` and report satisfied vs unsatisfied operations
    Status {
        /// Include Heuristic Structural Relations when evaluating relation requirements
        #[arg(long)]
        include_heuristic: bool,

        /// Optional repository/worktree directory (defaults to current working directory)
        #[arg(long)]
        path: Option<PathBuf>,

        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },

    /// Verify active Change Operations are satisfied and clear `.grafr/desired.trig` back to empty at rest
    Complete {
        /// Clear `.grafr/desired.trig` even if unsatisfied Change Operations remain
        #[arg(long)]
        force: bool,

        /// Include Heuristic Structural Relations when evaluating relation requirements
        #[arg(long)]
        include_heuristic: bool,

        /// Optional repository/worktree directory (defaults to current working directory)
        #[arg(long)]
        path: Option<PathBuf>,

        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },

    /// Generate a stakeholder Markdown spec or coding-agent handoff prompt from `.grafr/desired.trig`
    Brief {
        /// Output format (`markdown` or `prompt`)
        #[arg(long, default_value = "markdown")]
        format: String,

        /// Include Heuristic Structural Relations when evaluating the Change Plan
        #[arg(long)]
        include_heuristic: bool,

        /// Optional repository/worktree directory (defaults to current working directory)
        #[arg(long)]
        path: Option<PathBuf>,

        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum AddPlanOperation {
    /// Require a new or specific CodeEntity (`Module`, `Callable`, `TypeDefinition`, `Endpoint`, `DataStore`)
    RequireEntity {
        /// Expected entity kind (`Module`, `Callable`, `TypeDefinition`, `Endpoint`, `DataStore`)
        #[arg(long, visible_alias = "entity-kind")]
        kind: Option<String>,

        /// Optional explicit target or placeholder CodeEntity IRI
        #[arg(long, visible_aliases = ["target-entity", "entity"])]
        target: Option<String>,

        /// Optional repository-relative module/file path (e.g. `src/billing/refund.rs`)
        #[arg(long, visible_alias = "file")]
        repo_path: Option<String>,

        /// Optional qualified symbol name (e.g. `RefundService::issue_refund`)
        #[arg(long, visible_aliases = ["name", "symbol"])]
        qualified_name: Option<String>,

        /// Optional SKOS DomainConcept slug or IRI (`gr:boundConcept`)
        #[arg(long, visible_alias = "bound-concept")]
        concept: Option<String>,

        /// Optional required ArchitecturalRole(s) (`HttpHandler`, `Repository`, `EventPublisher`, `EventConsumer`)
        #[arg(long = "role", visible_alias = "has-role")]
        roles: Vec<String>,

        /// Optional natural-language behavioral summary attached directly to the RequireEntity
        #[arg(long, visible_alias = "prompt")]
        intent: Option<String>,

        /// Optional explicit operation IRI (defaults to deterministic zero-blank-node `change_operation_iri`)
        #[arg(long)]
        iri: Option<String>,

        /// Optional repository/worktree directory (defaults to current working directory)
        #[arg(long)]
        path: Option<PathBuf>,

        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },

    /// Require a Resolved StructuralRelation or ContractLink between source and target entities/modules
    RequireRelation {
        /// Source CodeEntity/Module IRI, `RequireEntity` operation IRI, or repo path
        #[arg(long, visible_aliases = ["source", "relation-source"])]
        from: String,

        /// Target CodeEntity/Module/ExternalSymbol IRI, `RequireEntity` operation IRI, or repo path
        #[arg(long, visible_aliases = ["target", "relation-target"])]
        to: String,

        /// Optional relation kind (`calls`, `depends_on`, `communicates_via`)
        #[arg(long, visible_alias = "relation-kind")]
        kind: Option<String>,

        /// Optional natural-language intent prompt
        #[arg(long, visible_alias = "prompt")]
        intent: Option<String>,

        /// Optional explicit operation IRI
        #[arg(long)]
        iri: Option<String>,

        /// Optional repository/worktree directory (defaults to current working directory)
        #[arg(long)]
        path: Option<PathBuf>,

        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },

    /// Forbid any Resolved StructuralRelation or ContractLink between source and target entities/modules/prefixes
    ForbidRelation {
        /// Source CodeEntity/Module IRI or repository-relative module/layer path prefix
        #[arg(long, visible_aliases = ["source", "relation-source"])]
        from: String,

        /// Forbidden target CodeEntity/Module/ExternalSymbol IRI, external package (`cargo:sqlx`), or module path prefix
        #[arg(long, visible_aliases = ["target", "relation-target", "to-external"])]
        to: String,

        /// Optional relation kind (`calls`, `depends_on`, `communicates_via`)
        #[arg(long, visible_alias = "relation-kind")]
        kind: Option<String>,

        /// Optional natural-language intent prompt
        #[arg(long, visible_alias = "prompt")]
        intent: Option<String>,

        /// Optional explicit operation IRI
        #[arg(long)]
        iri: Option<String>,

        /// Optional repository/worktree directory (defaults to current working directory)
        #[arg(long)]
        path: Option<PathBuf>,

        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },

    /// Attach a natural-language IntentSpec behavioral requirement to a target entity/operation or DomainConcept
    IntentSpec {
        /// Natural-language behavioral and acceptance requirement
        #[arg(long, visible_aliases = ["intent", "intent-prompt"])]
        prompt: String,

        /// Target CodeEntity/Module IRI, `RequireEntity` operation IRI, or repo path
        #[arg(long, visible_aliases = ["entity", "subject", "target-entity", "subject-entity"])]
        target: Option<String>,

        /// Optional SKOS DomainConcept slug or IRI (`gr:boundConcept`)
        #[arg(long, visible_alias = "bound-concept")]
        concept: Option<String>,

        /// Optional explicit operation IRI
        #[arg(long)]
        iri: Option<String>,

        /// Optional repository/worktree directory (defaults to current working directory)
        #[arg(long)]
        path: Option<PathBuf>,

        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
}

pub fn run(args: PlanArgs) -> anyhow::Result<()> {
    let exe = std::env::current_exe().context("resolve current grafr binary path")?;

    match args.action {
        PlanAction::Add { operation } => match operation {
            AddPlanOperation::RequireEntity {
                kind,
                target,
                repo_path,
                qualified_name,
                concept,
                roles,
                intent,
                iri,
                path,
                json,
            } => {
                let worktree_root = resolve_worktree(path)?;
                let client = DaemonClient::for_worktree(&worktree_root);
                let backend = PlanBackend::Daemon {
                    client: &client,
                    daemon_exe: &exe,
                };
                let report = add_require_entity(
                    &worktree_root,
                    &backend,
                    &RequireEntitySpec {
                        operation_iri: iri,
                        target_entity: target,
                        entity_kind: kind,
                        repo_path,
                        qualified_name,
                        bound_concept: concept,
                        required_roles: roles,
                        intent_prompt: intent,
                    },
                )?;
                print_added(&report, json)
            }
            AddPlanOperation::RequireRelation {
                from,
                to,
                kind,
                intent,
                iri,
                path,
                json,
            } => {
                let worktree_root = resolve_worktree(path)?;
                let client = DaemonClient::for_worktree(&worktree_root);
                let backend = PlanBackend::Daemon {
                    client: &client,
                    daemon_exe: &exe,
                };
                let report = add_require_relation(
                    &worktree_root,
                    &backend,
                    &RequireRelationSpec {
                        operation_iri: iri,
                        source: from,
                        target: to,
                        relation_kind: kind,
                        intent_prompt: intent,
                    },
                )?;
                print_added(&report, json)
            }
            AddPlanOperation::ForbidRelation {
                from,
                to,
                kind,
                intent,
                iri,
                path,
                json,
            } => {
                let worktree_root = resolve_worktree(path)?;
                let client = DaemonClient::for_worktree(&worktree_root);
                let backend = PlanBackend::Daemon {
                    client: &client,
                    daemon_exe: &exe,
                };
                let report = add_forbid_relation(
                    &worktree_root,
                    &backend,
                    &ForbidRelationSpec {
                        operation_iri: iri,
                        source: from,
                        target: to,
                        relation_kind: kind,
                        intent_prompt: intent,
                    },
                )?;
                print_added(&report, json)
            }
            AddPlanOperation::IntentSpec {
                prompt,
                target,
                concept,
                iri,
                path,
                json,
            } => {
                let worktree_root = resolve_worktree(path)?;
                let client = DaemonClient::for_worktree(&worktree_root);
                let backend = PlanBackend::Daemon {
                    client: &client,
                    daemon_exe: &exe,
                };
                let report = add_intent_spec(
                    &worktree_root,
                    &backend,
                    &IntentSpecInput {
                        operation_iri: iri,
                        target_entity: target,
                        bound_concept: concept,
                        intent_prompt: prompt,
                    },
                )?;
                print_added(&report, json)
            }
        },
        PlanAction::Bind {
            operation,
            entity,
            path,
            json,
        } => {
            let worktree_root = resolve_worktree(path)?;
            let client = DaemonClient::for_worktree(&worktree_root);
            let backend = PlanBackend::Daemon {
                client: &client,
                daemon_exe: &exe,
            };
            let report = bind_change_operation(&worktree_root, &backend, &operation, &entity)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!(
                    "Bound {} -> {} (satisfied={})",
                    report.operation_iri, report.realized_entity_iri, report.satisfied
                );
            }
            Ok(())
        }
        PlanAction::Remove {
            operation,
            path,
            json,
        } => {
            let worktree_root = resolve_worktree(path)?;
            let client = DaemonClient::for_worktree(&worktree_root);
            let backend = PlanBackend::Daemon {
                client: &client,
                daemon_exe: &exe,
            };
            let removed = remove_change_operation(&worktree_root, &backend, &operation)?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "operation_iri": operation,
                        "removed": removed,
                    }))?
                );
            } else if removed {
                println!("Removed ChangeOperation {operation}");
            } else {
                println!("ChangeOperation {operation} was not present in desired.trig");
            }
            Ok(())
        }
        PlanAction::Status {
            include_heuristic,
            path,
            json,
        } => {
            let worktree_root = resolve_worktree(path)?;
            let client = DaemonClient::for_worktree(&worktree_root);
            let backend = PlanBackend::Daemon {
                client: &client,
                daemon_exe: &exe,
            };
            let report = evaluate_change_plan(&worktree_root, &backend, include_heuristic)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else if !report.active {
                println!("Change Plan is empty at rest (0 active operations)");
            } else {
                println!(
                    "Change Plan status: {}/{} satisfied ({} unsatisfied)",
                    report.satisfied_count, report.total_operations, report.unsatisfied_count
                );
                for op in &report.operations {
                    let badge = if op.satisfied { "PASS" } else { "PEND" };
                    println!(
                        "  [{badge}] {} ({:?}): {}",
                        op.operation_iri, op.kind, op.message
                    );
                }
            }
            Ok(())
        }
        PlanAction::Complete {
            force,
            include_heuristic,
            path,
            json,
        } => {
            let worktree_root = resolve_worktree(path)?;
            let client = DaemonClient::for_worktree(&worktree_root);
            let backend = PlanBackend::Daemon {
                client: &client,
                daemon_exe: &exe,
            };
            let report = complete_change_plan(&worktree_root, &backend, force, include_heuristic)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!(
                    "Completed Change Plan (cleared {} operation(s); .grafr/desired.trig is now empty at rest)",
                    report.cleared_operations
                );
            }
            Ok(())
        }
        PlanAction::Brief {
            format,
            include_heuristic,
            path,
            json,
        } => {
            let norm_format = format.trim().to_ascii_lowercase();
            if norm_format != "markdown" && norm_format != "prompt" {
                anyhow::bail!("invalid --format '{format}'; expected 'markdown' or 'prompt'");
            }
            let worktree_root = resolve_worktree(path)?;
            let client = DaemonClient::for_worktree(&worktree_root);
            let backend = PlanBackend::Daemon {
                client: &client,
                daemon_exe: &exe,
            };
            let brief = grafr_server::brief::build_plan_brief_for_backend(
                &worktree_root,
                &backend,
                include_heuristic,
            )
            .map_err(anyhow::Error::msg)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&brief)?);
            } else if norm_format == "prompt" {
                println!("{}", brief.agent_prompt);
            } else {
                println!("{}", brief.markdown_spec);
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

fn print_added(report: &AddedPlanOperationReport, json: bool) -> anyhow::Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(report)?);
    } else {
        println!(
            "Added {:?} {} ({} desired quads)",
            report.kind, report.operation_iri, report.desired_quads
        );
    }
    Ok(())
}
