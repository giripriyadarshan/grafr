use std::path::PathBuf;

use anyhow::Context;
use clap::Args;
use grafr_core::scaffold::find_worktree_root;
use grafr_verify::governance::compute_governance_baseline_hash;
use grafr_verify::report::{VerificationOptions, VerificationReport};
use grafr_verify::verify_worktree;

#[derive(Debug, Args)]
pub struct VerifyArgs {
    /// Run in headless CI mode (non-interactive; shuts down any newly spawned daemon on exit)
    #[arg(long)]
    pub ci: bool,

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

    let options = VerificationOptions {
        baseline: args.baseline,
        allow_governance_edits: args.allow_governance_edits,
        include_heuristic: args.include_heuristic,
        ci: args.ci,
        extra_actual_ttl,
    };

    let report = verify_worktree(&worktree_root, &exe, &options)?;

    if args.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print_human_report(&report);
    }

    if !report.passed {
        anyhow::bail!("Grafr verification failed");
    }
    Ok(())
}

fn print_human_report(report: &VerificationReport) {
    let status = if report.passed { "PASSED" } else { "FAILED" };
    println!(
        "Verification {status} for {} (baseline={})",
        report.worktree.display(),
        report.baseline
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
            "  [PASS] Semantic Gate ({} shape file(s), {} plan op(s), filtered_heuristic={})",
            report.semantic_gate.shapes_files.len(),
            report.semantic_gate.change_plan_operations,
            report.semantic_gate.filtered_heuristic_relations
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
        println!("  [PASS] Behavioral Gate (0 commands configured)");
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
