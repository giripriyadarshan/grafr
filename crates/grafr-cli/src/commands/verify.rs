use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Context;
use clap::{Args, ValueEnum};
use grafr_core::daemon::client::DaemonClient;
use grafr_core::scaffold::find_worktree_root;
use grafr_core::store::GrafrStore;
use grafr_mcp::{ArchitectureDiffReport, get_architecture_diff_in_store};
use grafr_semantic::SemanticIndexer;
use grafr_verify::governance::compute_governance_baseline_hash;
use grafr_verify::receipt::{ArchDiffBrief, build_verification_receipt, render_pr_report_markdown};
use grafr_verify::report::{VerificationMode, VerificationOptions, VerificationReport};
use grafr_verify::verify_worktree;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub enum VerifyModeArg {
    Fast,
    Affected,
    #[default]
    Full,
}

impl From<VerifyModeArg> for VerificationMode {
    fn from(arg: VerifyModeArg) -> Self {
        match arg {
            VerifyModeArg::Fast => Self::Fast,
            VerifyModeArg::Affected => Self::Affected,
            VerifyModeArg::Full => Self::Full,
        }
    }
}

#[derive(Debug, Args)]
pub struct VerifyArgs {
    /// Run in headless CI mode (non-interactive; shuts down any newly spawned daemon on exit)
    #[arg(long)]
    pub ci: bool,

    /// Verification execution mode (`fast`, `affected`, or `full`)
    #[arg(long, value_enum, default_value_t = VerifyModeArg::Full)]
    pub mode: VerifyModeArg,

    /// Enforce Zero Undocumented Additions (every newly added public entity must have a documented SemanticBinding)
    #[arg(long)]
    pub require_bindings: bool,

    /// Git revision or pinned `blake3:<64-hex>` digest to compare protected Governance Artifacts against
    #[arg(long, default_value = "HEAD")]
    pub baseline: String,

    /// Compute and print the deterministic `blake3:<64-hex>` Governance Artifact baseline hash and exit
    #[arg(long)]
    pub print_baseline_hash: bool,

    /// Explicitly authorize uncommitted working-tree Governance Artifact edits (incompatible with `--ci`)
    #[arg(long, conflicts_with = "ci")]
    pub allow_governance_edits: bool,

    /// Include Heuristic Structural Relations during SHACL validation (excluded by default)
    #[arg(long)]
    pub include_heuristic: bool,

    /// Optional additional/snapshot actual structural graph Turtle file merged for validation
    #[arg(long = "actual-ttl")]
    pub actual_ttl: Option<PathBuf>,

    /// Emit machine-readable JSON verification report
    #[arg(long)]
    pub json: bool,

    /// Write executive-readable Markdown PR Architectural Review report to `<path>` (or `-` for stdout)
    #[arg(long = "pr-report")]
    pub pr_report: Option<PathBuf>,

    /// Write deterministic JSON Verification Receipt to `<path>` (or `-` for stdout)
    #[arg(long = "receipt")]
    pub receipt: Option<PathBuf>,

    /// Optional repository/worktree directory (defaults to current working directory)
    #[arg(long)]
    pub path: Option<PathBuf>,
}

pub fn run(args: VerifyArgs) -> anyhow::Result<()> {
    if args.ci && args.allow_governance_edits {
        anyhow::bail!(
            "--ci cannot be combined with --allow-governance-edits (CI verification must enforce Governance Artifact integrity)"
        );
    }
    let mode: VerificationMode = args.mode.into();
    if args.ci && mode == VerificationMode::Fast {
        anyhow::bail!(
            "--ci cannot be combined with --mode fast (CI verification must enforce Behavioral Gate checks)"
        );
    }

    let start_dir = match args.path {
        Some(p) => p,
        None => std::env::current_dir().context("determine current working directory")?,
    };
    let worktree_root = find_worktree_root(&start_dir)?;
    if args.print_baseline_hash {
        let digest = compute_governance_baseline_hash(&worktree_root)?;
        if args.json {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "baseline": digest,
                    "worktree": worktree_root,
                }))?
            );
        } else {
            println!("{digest}");
        }
        return Ok(());
    }
    let exe = std::env::current_exe().context("resolve current grafr binary path")?;
    let extra_actual_ttl = args.actual_ttl.map(|p| {
        if p.is_absolute() {
            p
        } else {
            start_dir.join(p)
        }
    });

    let include_heuristic = args.include_heuristic;
    let options = VerificationOptions {
        baseline: args.baseline,
        allow_governance_edits: args.allow_governance_edits,
        include_heuristic,
        ci: args.ci,
        extra_actual_ttl,
        mode,
        require_bindings: args.require_bindings,
    };

    let report = verify_worktree(&worktree_root, &exe, &options)?;

    let pr_stdout = args.pr_report.as_deref() == Some(Path::new("-"));
    let receipt_stdout = args.receipt.as_deref() == Some(Path::new("-"));

    if let Some(ref pr_path) = args.pr_report {
        let diff_brief = try_build_arch_diff_brief(&worktree_root, include_heuristic);
        let markdown = render_pr_report_markdown(&report, diff_brief.as_ref());
        write_output_or_stdout(pr_path, &markdown)?;
    }

    if let Some(ref receipt_path) = args.receipt {
        let receipt = build_verification_receipt(&worktree_root, &report)?;
        let json_str = serde_json::to_string_pretty(&receipt)?;
        write_output_or_stdout(receipt_path, &json_str)?;
    }

    if args.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else if !pr_stdout && !receipt_stdout {
        print_human_report(&report);
    }

    if !report.passed {
        anyhow::bail!("Grafr verification failed");
    }
    Ok(())
}

fn write_output_or_stdout(path: &Path, content: &str) -> anyhow::Result<()> {
    if path == Path::new("-") {
        println!("{content}");
        return Ok(());
    }
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .with_context(|| format!("create parent directory for {}", path.display()))?;
    }
    fs::write(path, format!("{content}\n"))
        .with_context(|| format!("write verification output to {}", path.display()))?;
    Ok(())
}

fn try_build_arch_diff_brief(
    worktree_root: &Path,
    include_heuristic: bool,
) -> Option<ArchDiffBrief> {
    let client = DaemonClient::for_worktree(worktree_root);
    let daemon_running = client
        .status_no_spawn()
        .map(|st| st.running)
        .unwrap_or(false);

    let diff: ArchitectureDiffReport = if daemon_running {
        let route =
            format!("/api/v1/graph/diff?baseline=HEAD&include_heuristic={include_heuristic}");
        match crate::commands::daemon::fetch_daemon_http(&client.metadata_path(), &route).and_then(
            |bytes| {
                serde_json::from_slice::<ArchitectureDiffReport>(&bytes)
                    .context("parse ArchitectureDiffReport from daemon")
            },
        ) {
            Ok(report) => report,
            Err(_) => {
                let store = GrafrStore::open_ephemeral(worktree_root).ok()?;
                let indexer = SemanticIndexer::new();
                indexer.index_and_reconcile(worktree_root, &store).ok()?;
                get_architecture_diff_in_store(worktree_root, &store, None, include_heuristic)
                    .ok()?
            }
        }
    } else {
        let store = GrafrStore::open_ephemeral(worktree_root).ok()?;
        let indexer = SemanticIndexer::new();
        indexer.index_and_reconcile(worktree_root, &store).ok()?;
        get_architecture_diff_in_store(worktree_root, &store, None, include_heuristic).ok()?
    };

    let mut modules_touched = BTreeSet::new();
    let mut added_entities = Vec::new();
    let mut modified_entities = Vec::new();
    let mut removed_entities = Vec::new();
    let mut endpoints_added = Vec::new();
    let mut endpoints_modified = Vec::new();
    let mut endpoints_removed = Vec::new();

    for e in &diff.added_entities {
        if !e.repo_path.is_empty() {
            modules_touched.insert(e.repo_path.clone());
        }
        let label = format!("{} `{}` ({})", e.entity_kind, e.qualified_name, e.repo_path);
        if e.entity_kind == "Endpoint" {
            endpoints_added.push(label.clone());
        }
        if e.entity_kind != "Module" {
            added_entities.push(label);
        }
    }
    for e in &diff.interface_changed_entities {
        if !e.repo_path.is_empty() {
            modules_touched.insert(e.repo_path.clone());
        }
        let label = format!("{} `{}` ({})", e.entity_kind, e.qualified_name, e.repo_path);
        if e.entity_kind == "Endpoint" {
            endpoints_modified.push(label.clone());
        }
        modified_entities.push(label);
    }
    for e in &diff.removed_entities {
        if !e.repo_path.is_empty() {
            modules_touched.insert(e.repo_path.clone());
        }
        let label = format!("{} `{}` ({})", e.entity_kind, e.qualified_name, e.repo_path);
        if e.entity_kind == "Endpoint" {
            endpoints_removed.push(label.clone());
        }
        if e.entity_kind != "Module" {
            removed_entities.push(label);
        }
    }

    let mut datastore_contracts = BTreeSet::new();
    for edge in diff.added_edges.iter().chain(diff.removed_edges.iter()) {
        if matches!(
            edge.relation_kind.as_str(),
            "readsFrom" | "writesTo" | "communicatesVia"
        ) || !edge.contract_keys.is_empty()
        {
            let keys = if edge.contract_keys.is_empty() {
                String::new()
            } else {
                format!(" [{}]", edge.contract_keys.join(", "))
            };
            let src = grafr_verify::receipt::humanize_iri(&edge.source_iri);
            let dst = grafr_verify::receipt::humanize_iri(&edge.target_iri);
            datastore_contracts.insert(format!("{src} {} {dst}{keys}", edge.relation_kind));
        }
    }

    let undocumented_public_entities = diff
        .undocumented_public_entities
        .iter()
        .map(|e| format!("{} `{}` ({})", e.entity_kind, e.qualified_name, e.repo_path))
        .collect();
    let newly_drifted_bindings = diff
        .newly_drifted_bindings
        .iter()
        .map(|b| {
            format!(
                "{} -> {}",
                grafr_verify::receipt::humanize_iri(&b.subject_entity_iri),
                grafr_verify::receipt::humanize_iri(&b.concept_iri)
            )
        })
        .collect();

    let risk_level = if !diff.out_of_scope_paths.is_empty()
        || !endpoints_removed.is_empty()
        || diff.interface_changed_entities.len() >= 3
    {
        Some("high".to_string())
    } else if !endpoints_modified.is_empty()
        || !endpoints_added.is_empty()
        || diff.affected_capabilities.len() >= 2
    {
        Some("medium".to_string())
    } else {
        Some("low".to_string())
    };

    Some(ArchDiffBrief {
        capabilities_touched: diff.affected_capabilities,
        modules_touched: modules_touched.into_iter().collect(),
        added_entities,
        modified_entities,
        removed_entities,
        endpoints_added,
        endpoints_modified,
        endpoints_removed,
        datastore_contracts: datastore_contracts.into_iter().collect(),
        out_of_scope_paths: diff.out_of_scope_paths,
        undocumented_public_entities,
        newly_drifted_bindings,
        risk_level,
    })
}

fn print_human_report(report: &VerificationReport) {
    let status = if report.passed { "PASSED" } else { "FAILED" };
    println!(
        "Verification {status} for {} (baseline={}, mode={:?}, scope_fence_passed={})",
        report.worktree.display(),
        report.baseline,
        report.mode,
        report.scope_fence_passed
    );

    if report.governance.passed {
        println!("  [PASS] Governance Artifact integrity");
    } else {
        println!(
            "  [FAIL] Governance Artifact integrity ({} violation(s)):",
            report.governance.violations.len()
        );
        for v in &report.governance.violations {
            println!("    - {} ({:?}): {}", v.path, v.kind, v.message);
        }
    }

    if report.semantic_gate.skipped {
        println!("  [SKIP] Semantic Gate (Change Plan & SHACL Architectural Invariants)");
    } else if report.semantic_gate.passed {
        println!(
            "  [PASS] Semantic Gate ({} shape file(s), {} plan op(s), filtered_heuristic={}, resolved_edges={}%)",
            report.semantic_gate.shapes_files.len(),
            report.semantic_gate.change_plan_operations,
            report.semantic_gate.filtered_heuristic_relations,
            report.edge_confidence_summary.resolved_percentage
        );
    } else {
        println!(
            "  [FAIL] Semantic Gate ({} unsatisfied plan op(s), {} SHACL violation(s)):",
            report.semantic_gate.unsatisfied_plan_operations.len(),
            report.semantic_gate.violations.len()
        );
        for op in &report.semantic_gate.unsatisfied_plan_operations {
            println!(
                "    - plan_op={} ({:?}): {}",
                op.operation_iri, op.kind, op.message
            );
        }
        for v in &report.semantic_gate.violations {
            println!(
                "    - focus={} component={} message={}",
                v.focus_node, v.constraint_component, v.message
            );
        }
    }

    if report.behavioral_gate.skipped && report.behavioral_gate.passed {
        println!(
            "  [PASS] Behavioral Gate ({})",
            report.behavioral_gate.trust_status
        );
    } else if report.behavioral_gate.skipped {
        println!(
            "  [SKIP] Behavioral Gate ({})",
            report.behavioral_gate.trust_status
        );
    } else if report.behavioral_gate.passed {
        println!(
            "  [PASS] Behavioral Gate ({} command(s) passed)",
            report.behavioral_gate.configured_commands
        );
    } else {
        println!(
            "  [FAIL] Behavioral Gate (trust_status={}):",
            report.behavioral_gate.trust_status
        );
        if let Some(ref err) = report.behavioral_gate.error {
            println!("    - {err}");
        }
        for res in &report.behavioral_gate.results {
            if !res.passed {
                println!(
                    "    - [{}] `{}` failed (exit={:?})",
                    res.phase, res.command, res.exit_code
                );
            }
        }
    }
}
