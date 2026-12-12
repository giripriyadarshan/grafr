//! Architectural Invariant SHACL validation, Governance Artifact tamper protection,
//! per-repository human trust ledger, and Behavioral Gate command execution.

pub mod behavioral;
pub mod governance;
pub mod report;
pub mod shacl_gate;
pub mod shapes;
pub mod trust;

use std::fs;
use std::path::Path;

use grafr_core::daemon::client::DaemonClient;

use crate::behavioral::evaluate_behavioral_gate;
use crate::governance::evaluate_governance_integrity;
use crate::report::{
    BehavioralGateReport, SemanticGateReport, VerificationOptions, VerificationReport, VerifyError,
};
use crate::shacl_gate::evaluate_semantic_gate;

/// Executes the Three-Stage Verification Oracle (Governance Artifact integrity check ->
/// SHACL Semantic Gate over Resolved relations -> trusted Behavioral Gate) for `worktree_root`.
pub fn verify_worktree(
    worktree_root: &Path,
    daemon_exe: &Path,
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
        return Ok(VerificationReport {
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
        });
    }

    let client = DaemonClient::for_worktree(&canonical_root);
    let daemon_was_running = client
        .status_no_spawn()
        .map(|st| st.running)
        .unwrap_or(false);

    // Stage 2: Semantic Gate (SHACL Architectural Invariants).
    let semantic_res = evaluate_semantic_gate(
        &canonical_root,
        daemon_exe,
        options.include_heuristic,
        options.extra_actual_ttl.as_deref(),
    );

    if options.ci && !daemon_was_running {
        let _ = client.stop_no_spawn();
    }

    let semantic_gate = semantic_res?;

    // Stage 3: Behavioral Gate (explicit configured commands gated on human trust ledger).
    let behavioral_gate = evaluate_behavioral_gate(&canonical_root)?;

    let passed = governance.passed && semantic_gate.passed && behavioral_gate.passed;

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
