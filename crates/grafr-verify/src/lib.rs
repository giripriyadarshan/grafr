//! Architectural Invariant SHACL validation, Governance Artifact tamper protection,
//! per-repository human trust ledger, and Behavioral Gate command execution.

pub mod behavioral;
pub mod governance;
pub mod plan;
pub mod receipt;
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

use crate::behavioral::{BehavioralGateContext, evaluate_behavioral_gate_with_context};
use crate::governance::evaluate_governance_integrity;
use crate::plan::{
    evaluate_change_plan_with_context, extract_required_test_commands, summarize_test_evidence,
};
use crate::report::{
    BehavioralGateReport, EdgeConfidenceSummary, SemanticGateReport, TestEvidenceSummary,
    VerificationMode, VerificationOptions, VerificationReport, VerifyError,
};
use crate::shacl_gate::{
    execute_prepared_semantic_gate, prepare_semantic_gate_inputs_with_options,
};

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
    if options.ci && options.mode == VerificationMode::Fast {
        return Err(VerifyError::InvalidMode(
            "--ci cannot be combined with --mode fast (CI verification must run Behavioral Gate checks)"
                .to_string(),
        ));
    }

    let canonical_root =
        fs::canonicalize(worktree_root).unwrap_or_else(|_| worktree_root.to_path_buf());
    let grafr_dir = canonical_root.join(".grafr");
    if !grafr_dir.join("ontology.ttl").is_file() {
        return Err(VerifyError::NotInitialized(
            canonical_root.display().to_string(),
        ));
    }

    // Stage 1: Governance Artifact integrity & Scope Fence check against `baseline`.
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
    let prepared_res = prepare_semantic_gate_inputs_with_options(&canonical_root, backend, options);

    if let VerifyBackend::Daemon { client, .. } = backend
        && options.ci
        && !daemon_was_running
    {
        let _ = client.stop_no_spawn();
    }

    let mut prepared = prepared_res?;
    let desired_triples = std::mem::take(&mut prepared.desired_triples);
    let actual_triples = std::mem::take(&mut prepared.actual_triples);
    let semantic_triples = std::mem::take(&mut prepared.semantic_triples);
    let mut plan_eval_ctx = std::mem::take(&mut prepared.plan_eval_context);

    let mut semantic_gate = execute_prepared_semantic_gate(prepared)?;
    let required_test_commands = extract_required_test_commands(&desired_triples);

    // Stage 3: Behavioral Gate (explicit configured commands + trusted `gr:requiredTestCommand`).
    let beh_ctx = BehavioralGateContext {
        mode: options.mode,
        baseline: &options.baseline,
        actual_triples: &actual_triples,
        required_test_commands: &required_test_commands,
    };
    let (behavioral_gate, plan_cmd_results) =
        evaluate_behavioral_gate_with_context(&canonical_root, governance.passed, &beh_ctx)?;

    // Reconcile Stage 3 `gr:requiredTestCommand` outcomes back onto `RequireTest` /
    // `AcceptanceCriterion` / `IntentSpec` plan operations when Stage 3 was eligible to run.
    if options.mode != VerificationMode::Fast && !required_test_commands.is_empty() {
        plan_eval_ctx.check_test_commands = true;
        plan_eval_ctx.command_results = plan_cmd_results;
        let updated_plan = evaluate_change_plan_with_context(
            &desired_triples,
            &actual_triples,
            &semantic_triples,
            options.include_heuristic,
            &plan_eval_ctx,
        );
        semantic_gate.test_evidence_summary = summarize_test_evidence(&updated_plan);
        semantic_gate.unsatisfied_plan_operations = updated_plan
            .operations
            .into_iter()
            .filter(|op| !op.satisfied)
            .collect();
        semantic_gate.passed = semantic_gate.violations.is_empty()
            && semantic_gate.unsatisfied_plan_operations.is_empty();
    }

    let passed = evaluate_three_stage_verdict(
        governance.passed,
        semantic_gate.passed,
        behavioral_gate.passed,
    );
    let scope_fence_passed = governance.scope_fence_passed();
    let test_evidence_summary = semantic_gate.test_evidence_summary.clone();
    let edge_confidence_summary = semantic_gate.edge_confidence_summary.clone();

    Ok(VerificationReport {
        passed,
        worktree: canonical_root,
        baseline: options.baseline.clone(),
        include_heuristic: options.include_heuristic,
        mode: options.mode,
        scope_fence_passed,
        test_evidence_summary,
        edge_confidence_summary,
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
    let scope_fence_passed = governance.scope_fence_passed();
    VerificationReport {
        passed: false,
        worktree: canonical_root,
        baseline: options.baseline.clone(),
        include_heuristic: options.include_heuristic,
        mode: options.mode,
        scope_fence_passed,
        test_evidence_summary: TestEvidenceSummary::default(),
        edge_confidence_summary: EdgeConfidenceSummary::default(),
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
            test_evidence_summary: TestEvidenceSummary::default(),
            edge_confidence_summary: EdgeConfidenceSummary::default(),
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
