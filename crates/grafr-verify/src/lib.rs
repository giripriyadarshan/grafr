//! Architectural Invariant SHACL validation, Governance Artifact tamper protection,
//! per-repository human trust ledger, and Behavioral Gate command execution.

pub mod behavioral;
pub mod governance;
pub mod plan;
pub mod report;
pub mod shacl_gate;
pub mod shapes;
pub mod trust;

use std::fs;
use std::path::Path;

use grafr_core::daemon::client::DaemonClient;
use grafr_core::daemon::server::WorktreeIndexer;
use grafr_core::store::GrafrStore;
use grafr_kernel::governance::evaluate_three_stage_verdict;

use crate::behavioral::evaluate_behavioral_gate_with_governance;
use crate::governance::evaluate_governance_integrity;
use crate::report::{
    BehavioralGateReport, SemanticGateReport, VerificationOptions, VerificationReport, VerifyError,
};
use crate::shacl_gate::evaluate_semantic_gate_with_backend;

/// Execution target allowing the Three-Stage Verification Oracle to run either
/// out-of-process over `.grafr/daemon.sock` (`grafr verify` CLI) or directly in-process
/// inside the worktree daemon (`verify_changes` MCP tool and `/api/v1/verify/run`).
pub enum VerifyBackend<'a> {
    Store {
        store: &'a GrafrStore,
        indexer: &'a dyn WorktreeIndexer,
    },
    Daemon {
        client: &'a DaemonClient,
        daemon_exe: &'a Path,
    },
}

/// Executes the Three-Stage Verification Oracle (Governance Artifact integrity check ->
/// Change Plan + SHACL Semantic Gate over Resolved relations -> trusted Behavioral Gate)
/// for `worktree_root` via `DaemonClient`.
pub fn verify_worktree(
    worktree_root: &Path,
    daemon_exe: &Path,
    options: &VerificationOptions,
) -> Result<VerificationReport, VerifyError> {
    let canonical_root =
        fs::canonicalize(worktree_root).unwrap_or_else(|_| worktree_root.to_path_buf());
    let client = DaemonClient::for_worktree(&canonical_root);
    let backend = VerifyBackend::Daemon {
        client: &client,
        daemon_exe,
    };
    verify_worktree_with_backend(&canonical_root, &backend, options)
}

/// Executes the Three-Stage Verification Oracle against any `VerifyBackend` (`Store` or `Daemon`).
pub fn verify_worktree_with_backend(
    worktree_root: &Path,
    backend: &VerifyBackend<'_>,
    options: &VerificationOptions,
) -> Result<VerificationReport, VerifyError> {
    let canonical_root =
        fs::canonicalize(worktree_root).unwrap_or_else(|_| worktree_root.to_path_buf());
    let grafr_dir = canonical_root.join(".grafr");
    if !grafr_dir.join("ontology.ttl").is_file() {
        return Err(VerifyError::NotInitialized(
            canonical_root.display().to_string(),
        ));
    }

    // Stage 1: Governance Artifact integrity check against `baseline` (`HEAD` by default).
    let governance = evaluate_governance_integrity(
        &canonical_root,
        &options.baseline,
        options.allow_governance_edits,
    )?;

    if !governance.passed {
        return Ok(skipped_report_on_governance_failure(
            canonical_root,
            options,
            governance,
        ));
    }

    let daemon_was_running = match backend {
        VerifyBackend::Daemon { client, .. } => client
            .status_no_spawn()
            .map(|st| st.running)
            .unwrap_or(false),
        VerifyBackend::Store { .. } => true,
    };

    // Stage 2: Semantic Gate (Change Plan convergence + SHACL Architectural Invariants).
    let semantic_res = evaluate_semantic_gate_with_backend(
        &canonical_root,
        backend,
        options.include_heuristic,
        options.extra_actual_ttl.as_deref(),
    );

    if let VerifyBackend::Daemon { client, .. } = backend
        && options.ci
        && !daemon_was_running
    {
        let _ = client.stop_no_spawn();
    }

    let semantic_gate = semantic_res?;

    // Stage 3: Behavioral Gate (explicit configured commands gated on human trust ledger).
    let behavioral_gate =
        evaluate_behavioral_gate_with_governance(&canonical_root, governance.passed)?;

    let passed = evaluate_three_stage_verdict(
        governance.passed,
        semantic_gate.passed,
        behavioral_gate.passed,
    );

    Ok(VerificationReport {
        passed,
        worktree: canonical_root,
        baseline: options.baseline.clone(),
        include_heuristic: options.include_heuristic,
        governance,
        semantic_gate,
        behavioral_gate,
    })
}

pub fn skipped_report_on_governance_failure(
    canonical_root: std::path::PathBuf,
    options: &VerificationOptions,
    governance: crate::report::GovernanceReport,
) -> VerificationReport {
    VerificationReport {
        passed: false,
        worktree: canonical_root,
        baseline: options.baseline.clone(),
        include_heuristic: options.include_heuristic,
        governance,
        semantic_gate: SemanticGateReport {
            passed: false,
            skipped: true,
            shapes_files: Vec::new(),
            include_heuristic: options.include_heuristic,
            filtered_heuristic_relations: 0,
            change_plan_operations: 0,
            unsatisfied_plan_operations: Vec::new(),
            violations: Vec::new(),
        },
        behavioral_gate: BehavioralGateReport {
            passed: false,
            skipped: true,
            trusted: false,
            trust_status: "skipped_due_to_governance_failure".to_string(),
            configured_commands: 0,
            results: Vec::new(),
            error: None,
        },
    }
}
