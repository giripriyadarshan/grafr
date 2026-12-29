use std::path::PathBuf;

use anyhow::Context;
use clap::{Args, Subcommand};
use grafr_core::daemon::client::DaemonClient;
use grafr_core::scaffold::find_worktree_root;
use grafr_verify::plan::{
    AcceptanceCriterionSpec, AddedPlanOperationReport, ForbidEntitySpec, ForbidRelationSpec,
    FreezeInterfaceSpec, IntentSpecInput, PlanActor, PlanBackend, RequireContractSpec,
    RequireEntitySpec, RequireRelationSpec, RequireTestSpec, ScopeFenceSpec,
    add_acceptance_criterion, add_forbid_entity, add_forbid_relation, add_freeze_interface,
    add_intent_spec, add_require_contract, add_require_entity, add_require_relation,
    add_require_test, add_scope_fence, approve_plan_draft, bind_change_operation,
    complete_change_plan, discard_plan_draft, evaluate_change_plan, read_plan_draft_with_backend,
    remove_change_operation, simulate_change_plan_with_backend,
};

#[derive(Debug, Args)]
pub struct PlanArgs {
    #[command(subcommand)]
    pub action: PlanAction,
}

#[derive(Debug, Subcommand)]
pub enum PlanAction {
    /// Add a typed ChangeOperation (`require-entity`, `require-relation`, `forbid-relation`, `intent-spec`, `scope-fence`, `require-contract`, `forbid-entity`, `freeze-interface`, `require-test`, `acceptance-criterion`) to `.grafr/desired.trig`
    Add {
        #[command(subcommand)]
        operation: AddPlanOperation,
    },

    /// Add a `gr:ScopeFence` edit boundary to `.grafr/desired.trig`
    AddScopeFence(ScopeFenceArgs),

    /// Add a `gr:RequireContract` endpoint/schema assertion to `.grafr/desired.trig`
    AddRequireContract(RequireContractArgs),

    /// Add a `gr:ForbidEntity` removal assertion to `.grafr/desired.trig`
    AddForbidEntity(ForbidEntityArgs),

    /// Add a `gr:FreezeInterface` API fingerprint freeze to `.grafr/desired.trig`
    AddFreezeInterface(FreezeInterfaceArgs),

    /// Add a `gr:RequireTest` test traceability / trusted command assertion to `.grafr/desired.trig`
    AddRequireTest(RequireTestArgs),

    /// Add a `gr:AcceptanceCriterion` requirement to `.grafr/desired.trig`
    AddAcceptanceCriterion(AcceptanceCriterionArgs),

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

    /// Simulate the active Change Plan (or `--draft`) against SHACL Architectural Invariants without mutating disk state
    Simulate {
        /// Simulate the staged `.grafr/plan-draft.trig` instead of `.grafr/desired.trig`
        #[arg(long)]
        draft: bool,

        /// Include Heuristic Structural Relations during simulation
        #[arg(long)]
        include_heuristic: bool,

        /// Optional repository/worktree directory (defaults to current working directory)
        #[arg(long)]
        path: Option<PathBuf>,

        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },

    /// Inspect or discard a staged Change Plan draft in `.grafr/plan-draft.trig`
    Draft {
        #[command(subcommand)]
        action: PlanDraftAction,
    },

    /// Approve `.grafr/plan-draft.trig` and promote it atomically to `.grafr/desired.trig` (human-only)
    Approve {
        /// Overwrite an existing non-empty active Change Plan in `.grafr/desired.trig`
        #[arg(long)]
        replace_active: bool,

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
pub enum PlanDraftAction {
    /// Show and evaluate the staged Change Plan draft in `.grafr/plan-draft.trig`
    Show {
        /// Include Heuristic Structural Relations when evaluating the draft
        #[arg(long)]
        include_heuristic: bool,

        /// Optional repository/worktree directory (defaults to current working directory)
        #[arg(long)]
        path: Option<PathBuf>,

        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },

    /// Discard `.grafr/plan-draft.trig`
    Discard {
        /// Optional repository/worktree directory (defaults to current working directory)
        #[arg(long)]
        path: Option<PathBuf>,

        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Args)]
pub struct ScopeFenceArgs {
    /// Allowed repository-relative path prefix (repeatable)
    #[arg(long = "allow", visible_alias = "allowed-prefix")]
    pub allow: Vec<String>,

    /// Frozen repository-relative path prefix; always overrides `--allow` (repeatable)
    #[arg(long = "freeze", visible_alias = "frozen-prefix")]
    pub freeze: Vec<String>,

    /// Optional natural-language intent prompt
    #[arg(long, visible_alias = "prompt")]
    pub intent: Option<String>,

    /// Optional explicit operation IRI
    #[arg(long)]
    pub iri: Option<String>,

    /// Optional repository/worktree directory (defaults to current working directory)
    #[arg(long)]
    pub path: Option<PathBuf>,

    /// Emit machine-readable JSON output
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct RequireContractArgs {
    /// Normalized contract key (e.g. `http:POST:/api/v1/refunds`, `rpc:billing.refund`, `sql:refunds`)
    #[arg(long, visible_alias = "contract-key")]
    pub key: String,

    /// Optional target CodeEntity/Module/Endpoint IRI or path
    #[arg(long, visible_aliases = ["target-entity", "entity"])]
    pub target: Option<String>,

    /// Optional polarity (`provider`, `consumer`, or `producer`)
    #[arg(long)]
    pub polarity: Option<String>,

    /// Optional natural-language intent prompt
    #[arg(long, visible_alias = "prompt")]
    pub intent: Option<String>,

    /// Optional explicit operation IRI
    #[arg(long)]
    pub iri: Option<String>,

    /// Optional repository/worktree directory (defaults to current working directory)
    #[arg(long)]
    pub path: Option<PathBuf>,

    /// Emit machine-readable JSON output
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct ForbidEntityArgs {
    /// Deprecated/removed CodeEntity or Module IRI or path (`src/legacy.rs` or `src/legacy.rs#fn`)
    #[arg(long, visible_aliases = ["target-entity", "entity"])]
    pub target: String,

    /// Optional natural-language intent prompt
    #[arg(long, visible_alias = "prompt")]
    pub intent: Option<String>,

    /// Optional explicit operation IRI
    #[arg(long)]
    pub iri: Option<String>,

    /// Optional repository/worktree directory (defaults to current working directory)
    #[arg(long)]
    pub path: Option<PathBuf>,

    /// Emit machine-readable JSON output
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct FreezeInterfaceArgs {
    /// Target CodeEntity/Module IRI or `path#symbol` whose interface fingerprint is frozen
    #[arg(long, visible_aliases = ["target-entity", "entity"])]
    pub target: String,

    /// Optional explicit `blake3:...` expected fingerprint (auto-populated from graph:actual when omitted)
    #[arg(long, visible_alias = "expected-fingerprint")]
    pub fingerprint: Option<String>,

    /// Optional natural-language intent prompt
    #[arg(long, visible_alias = "prompt")]
    pub intent: Option<String>,

    /// Optional explicit operation IRI
    #[arg(long)]
    pub iri: Option<String>,

    /// Optional repository/worktree directory (defaults to current working directory)
    #[arg(long)]
    pub path: Option<PathBuf>,

    /// Emit machine-readable JSON output
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct RequireTestArgs {
    /// Target CodeEntity/Module IRI, `RequireEntity` op IRI, or path requiring `gr:verifies` test coverage
    #[arg(long, visible_aliases = ["target-entity", "entity"])]
    pub target: Option<String>,

    /// Optional explicitly trusted command from `[verification]` / `[verification.scoped]`
    #[arg(long)]
    pub command: Option<String>,

    /// Optional `IntentSpec` operation IRI linked to this test requirement
    #[arg(long)]
    pub linked_intent: Option<String>,

    /// Optional natural-language intent prompt
    #[arg(long, visible_alias = "prompt")]
    pub intent: Option<String>,

    /// Optional explicit operation IRI
    #[arg(long)]
    pub iri: Option<String>,

    /// Optional repository/worktree directory (defaults to current working directory)
    #[arg(long)]
    pub path: Option<PathBuf>,

    /// Emit machine-readable JSON output
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct AcceptanceCriterionArgs {
    /// Natural-language acceptance requirement
    #[arg(long, visible_aliases = ["intent", "intent-prompt"])]
    pub prompt: String,

    /// Optional target CodeEntity/Module IRI or path
    #[arg(long, visible_aliases = ["target-entity", "entity"])]
    pub target: Option<String>,

    /// Optional explicitly trusted command from `[verification]` / `[verification.scoped]`
    #[arg(long)]
    pub command: Option<String>,

    /// Optional `IntentSpec` operation IRI linked to this criterion
    #[arg(long)]
    pub linked_intent: Option<String>,

    /// Optional explicit operation IRI
    #[arg(long)]
    pub iri: Option<String>,

    /// Optional repository/worktree directory (defaults to current working directory)
    #[arg(long)]
    pub path: Option<PathBuf>,

    /// Emit machine-readable JSON output
    #[arg(long)]
    pub json: bool,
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

        /// Enforce Zero Undocumented Additions (`gr:requireSemanticBinding true`)
        #[arg(long)]
        require_bindings: bool,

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

        /// Optional relation kind (`calls`, `depends_on`, `communicates_via`, `implements`, `extends`, ...)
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

        /// Optional relation kind (`calls`, `depends_on`, `communicates_via`, `implements`, `extends`, ...)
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

        /// Optional target entity/path requiring `gr:verifies` test coverage
        #[arg(long)]
        test_target: Option<String>,

        /// Optional trusted test command from `[verification]` / `[verification.scoped]`
        #[arg(long)]
        test_command: Option<String>,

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

    /// Declare allowed and/or frozen edit boundaries (`gr:ScopeFence`)
    ScopeFence(ScopeFenceArgs),

    /// Require a normalized HTTP/RPC/SQL contract (`gr:RequireContract`)
    RequireContract(RequireContractArgs),

    /// Assert a deprecated/removed entity no longer exists (`gr:ForbidEntity`)
    ForbidEntity(ForbidEntityArgs),

    /// Freeze an entity's `gr:interfaceFingerprint` (`gr:FreezeInterface`)
    FreezeInterface(FreezeInterfaceArgs),

    /// Require `gr:verifies` test coverage and/or a trusted test command (`gr:RequireTest`)
    RequireTest(RequireTestArgs),

    /// Add an acceptance criterion (`gr:AcceptanceCriterion`)
    AcceptanceCriterion(AcceptanceCriterionArgs),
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
                require_bindings,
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
                        require_semantic_binding: require_bindings.then_some(true),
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
                test_target,
                test_command,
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
                        required_test_target: test_target,
                        required_test_command: test_command,
                    },
                )?;
                print_added(&report, json)
            }
            AddPlanOperation::ScopeFence(a) => run_add_scope_fence(&exe, a),
            AddPlanOperation::RequireContract(a) => run_add_require_contract(&exe, a),
            AddPlanOperation::ForbidEntity(a) => run_add_forbid_entity(&exe, a),
            AddPlanOperation::FreezeInterface(a) => run_add_freeze_interface(&exe, a),
            AddPlanOperation::RequireTest(a) => run_add_require_test(&exe, a),
            AddPlanOperation::AcceptanceCriterion(a) => run_add_acceptance_criterion(&exe, a),
        },
        PlanAction::AddScopeFence(a) => run_add_scope_fence(&exe, a),
        PlanAction::AddRequireContract(a) => run_add_require_contract(&exe, a),
        PlanAction::AddForbidEntity(a) => run_add_forbid_entity(&exe, a),
        PlanAction::AddFreezeInterface(a) => run_add_freeze_interface(&exe, a),
        PlanAction::AddRequireTest(a) => run_add_require_test(&exe, a),
        PlanAction::AddAcceptanceCriterion(a) => run_add_acceptance_criterion(&exe, a),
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
        PlanAction::Simulate {
            draft,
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
            let sim = simulate_change_plan_with_backend(
                &worktree_root,
                &backend,
                draft,
                include_heuristic,
            )?;
            if json {
                println!("{}", serde_json::to_string_pretty(&sim)?);
            } else {
                println!(
                    "Pre-flight simulation: predicted_passed={} risk_level={} new_violations={} preexisting_violations={}",
                    sim.predicted_passed,
                    sim.risk_level,
                    sim.new_violations.len(),
                    sim.preexisting_violation_count
                );
                if !sim.affected_capabilities.is_empty() {
                    println!(
                        "  Affected capabilities: {}",
                        sim.affected_capabilities.join(", ")
                    );
                }
                if !sim.affected_endpoints.is_empty() {
                    println!(
                        "  Affected endpoints: {}",
                        sim.affected_endpoints.join(", ")
                    );
                }
                for w in &sim.breaking_contract_warnings {
                    println!("  [WARN] {w}");
                }
                for v in &sim.new_violations {
                    println!("  [VIOLATION] focus={} message={}", v.focus_node, v.message);
                }
                println!(
                    "  Edge confidence: {}% resolved ({} resolved, {} heuristic)",
                    sim.edge_confidence_summary.resolved_percentage,
                    sim.edge_confidence_summary.resolved_edges_in_slice,
                    sim.edge_confidence_summary.heuristic_edges_in_slice
                );
            }
            Ok(())
        }
        PlanAction::Draft { action } => match action {
            PlanDraftAction::Show {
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
                let status =
                    read_plan_draft_with_backend(&worktree_root, &backend, include_heuristic)?;
                if json {
                    println!("{}", serde_json::to_string_pretty(&status)?);
                } else if !status.has_draft {
                    println!("No active Change Plan draft in .grafr/plan-draft.trig");
                } else {
                    println!(
                        "Draft Change Plan ({} quads, agent={}): {}/{} satisfied",
                        status.draft_quad_count,
                        status.agent_id.as_deref().unwrap_or("unknown"),
                        status.plan.satisfied_count,
                        status.plan.total_operations
                    );
                    for op in &status.plan.operations {
                        let badge = if op.satisfied { "PASS" } else { "PEND" };
                        println!(
                            "  [{badge}] {} ({:?}): {}",
                            op.operation_iri, op.kind, op.message
                        );
                    }
                }
                Ok(())
            }
            PlanDraftAction::Discard { path, json } => {
                let worktree_root = resolve_worktree(path)?;
                let discarded = discard_plan_draft(&worktree_root, PlanActor::HumanLocal)?;
                if json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "discarded": discarded,
                        }))?
                    );
                } else if discarded {
                    println!("Discarded .grafr/plan-draft.trig");
                } else {
                    println!("No .grafr/plan-draft.trig existed");
                }
                Ok(())
            }
        },
        PlanAction::Approve {
            replace_active,
            path,
            json,
        } => {
            let worktree_root = resolve_worktree(path)?;
            let client = DaemonClient::for_worktree(&worktree_root);
            let backend = PlanBackend::Daemon {
                client: &client,
                daemon_exe: &exe,
            };
            let report = approve_plan_draft(
                &worktree_root,
                &backend,
                PlanActor::HumanLocal,
                replace_active,
            )?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!(
                    "Approved draft into .grafr/desired.trig ({} operation(s); {}/{} satisfied)",
                    report.total_operations, report.satisfied_count, report.total_operations
                );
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

fn run_add_scope_fence(exe: &std::path::Path, a: ScopeFenceArgs) -> anyhow::Result<()> {
    let worktree_root = resolve_worktree(a.path)?;
    let client = DaemonClient::for_worktree(&worktree_root);
    let backend = PlanBackend::Daemon {
        client: &client,
        daemon_exe: exe,
    };
    let report = add_scope_fence(
        &worktree_root,
        &backend,
        &ScopeFenceSpec {
            operation_iri: a.iri,
            allowed_prefixes: a.allow,
            frozen_prefixes: a.freeze,
            intent_prompt: a.intent,
        },
    )?;
    print_added(&report, a.json)
}

fn run_add_require_contract(exe: &std::path::Path, a: RequireContractArgs) -> anyhow::Result<()> {
    let worktree_root = resolve_worktree(a.path)?;
    let client = DaemonClient::for_worktree(&worktree_root);
    let backend = PlanBackend::Daemon {
        client: &client,
        daemon_exe: exe,
    };
    let report = add_require_contract(
        &worktree_root,
        &backend,
        &RequireContractSpec {
            operation_iri: a.iri,
            target_entity: a.target,
            contract_key: a.key,
            polarity: a.polarity,
            intent_prompt: a.intent,
        },
    )?;
    print_added(&report, a.json)
}

fn run_add_forbid_entity(exe: &std::path::Path, a: ForbidEntityArgs) -> anyhow::Result<()> {
    let worktree_root = resolve_worktree(a.path)?;
    let client = DaemonClient::for_worktree(&worktree_root);
    let backend = PlanBackend::Daemon {
        client: &client,
        daemon_exe: exe,
    };
    let report = add_forbid_entity(
        &worktree_root,
        &backend,
        &ForbidEntitySpec {
            operation_iri: a.iri,
            target: a.target,
            intent_prompt: a.intent,
        },
    )?;
    print_added(&report, a.json)
}

fn run_add_freeze_interface(exe: &std::path::Path, a: FreezeInterfaceArgs) -> anyhow::Result<()> {
    let worktree_root = resolve_worktree(a.path)?;
    let client = DaemonClient::for_worktree(&worktree_root);
    let backend = PlanBackend::Daemon {
        client: &client,
        daemon_exe: exe,
    };
    let report = add_freeze_interface(
        &worktree_root,
        &backend,
        &FreezeInterfaceSpec {
            operation_iri: a.iri,
            target_entity: a.target,
            expected_fingerprint: a.fingerprint,
            intent_prompt: a.intent,
        },
    )?;
    print_added(&report, a.json)
}

fn run_add_require_test(exe: &std::path::Path, a: RequireTestArgs) -> anyhow::Result<()> {
    let worktree_root = resolve_worktree(a.path)?;
    let client = DaemonClient::for_worktree(&worktree_root);
    let backend = PlanBackend::Daemon {
        client: &client,
        daemon_exe: exe,
    };
    let report = add_require_test(
        &worktree_root,
        &backend,
        &RequireTestSpec {
            operation_iri: a.iri,
            target: a.target,
            command: a.command,
            linked_intent: a.linked_intent,
            intent_prompt: a.intent,
        },
    )?;
    print_added(&report, a.json)
}

fn run_add_acceptance_criterion(
    exe: &std::path::Path,
    a: AcceptanceCriterionArgs,
) -> anyhow::Result<()> {
    let worktree_root = resolve_worktree(a.path)?;
    let client = DaemonClient::for_worktree(&worktree_root);
    let backend = PlanBackend::Daemon {
        client: &client,
        daemon_exe: exe,
    };
    let report = add_acceptance_criterion(
        &worktree_root,
        &backend,
        &AcceptanceCriterionSpec {
            operation_iri: a.iri,
            target: a.target,
            command: a.command,
            linked_intent: a.linked_intent,
            intent_prompt: a.prompt,
        },
    )?;
    print_added(&report, a.json)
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
