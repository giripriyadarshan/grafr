//! Structured machine- and human-readable verification, trust, and SHACL shape reports.

use std::collections::BTreeSet;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use grafr_core::config::ConfigError;
use grafr_core::daemon::client::DaemonClientError;
use grafr_core::daemon::protocol::CachedVerificationSummary;
use grafr_core::daemon::server::DaemonHandle;
use grafr_core::rdf::RdfError;
use grafr_core::scaffold::ScaffoldError;
use grafr_core::store::StoreError;

#[derive(Debug, Error)]
pub enum VerifyError {
    #[error("repository at '{0}' is not initialized; run `grafr init` first")]
    NotInitialized(String),

    #[error("I/O error during verification: {0}")]
    Io(#[from] std::io::Error),

    #[error(transparent)]
    Config(#[from] ConfigError),

    #[error(transparent)]
    Rdf(#[from] RdfError),

    #[error(transparent)]
    Scaffold(#[from] ScaffoldError),

    #[error(transparent)]
    Daemon(#[from] DaemonClientError),

    #[error(transparent)]
    Store(#[from] StoreError),

    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("SHACL validation engine error: {0}")]
    ShaclEngine(String),

    #[error("worktree indexing error: {0}")]
    Index(String),

    #[error("invalid template configuration: {0}")]
    InvalidTemplate(String),

    #[error("invalid Change Plan operation: {0}")]
    InvalidPlan(String),

    #[error("Change Plan is not yet converged: {0}")]
    PlanUnsatisfied(String),

    #[error("trust confirmation error: {0}")]
    Trust(String),

    #[error("invalid verification mode: {0}")]
    InvalidMode(String),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationMode {
    Fast,
    Affected,
    #[default]
    Full,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestEvidenceSummary {
    pub verified_with_test: usize,
    pub verified_with_contract: usize,
    pub advisory_no_evidence: usize,
    pub require_test_total: usize,
    pub require_test_satisfied: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EdgeConfidenceSummary {
    pub resolved_edges_in_slice: usize,
    pub heuristic_edges_in_slice: usize,
    pub resolved_percentage: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationOptions {
    pub baseline: String,
    pub allow_governance_edits: bool,
    pub include_heuristic: bool,
    pub ci: bool,
    pub extra_actual_ttl: Option<PathBuf>,
    #[serde(default)]
    pub mode: VerificationMode,
    #[serde(default)]
    pub require_bindings: bool,
}

impl Default for VerificationOptions {
    fn default() -> Self {
        Self {
            baseline: "HEAD".to_string(),
            allow_governance_edits: false,
            include_heuristic: false,
            ci: false,
            extra_actual_ttl: None,
            mode: VerificationMode::Full,
            require_bindings: false,
        }
    }
}

const fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationReport {
    pub passed: bool,
    pub worktree: PathBuf,
    pub baseline: String,
    pub include_heuristic: bool,
    #[serde(default)]
    pub mode: VerificationMode,
    #[serde(default = "default_true")]
    pub scope_fence_passed: bool,
    #[serde(default)]
    pub test_evidence_summary: TestEvidenceSummary,
    #[serde(default)]
    pub edge_confidence_summary: EdgeConfidenceSummary,
    pub governance: GovernanceReport,
    pub semantic_gate: SemanticGateReport,
    pub behavioral_gate: BehavioralGateReport,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GovernanceViolationKind {
    Modified,
    Added,
    Deleted,
    UnauthorizedPlanEdit,
    OutOfScopeEdit,
    FrozenPathModified,
    InvalidBaseline,
    ParseError,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GovernanceViolation {
    pub path: String,
    pub kind: GovernanceViolationKind,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GovernanceReport {
    pub passed: bool,
    pub baseline: String,
    pub allow_governance_edits: bool,
    pub authorized_realized_by_count: usize,
    pub violations: Vec<GovernanceViolation>,
}

impl GovernanceReport {
    /// Returns `true` iff no `OutOfScopeEdit` or `FrozenPathModified` violation was emitted
    /// (or `--allow-governance-edits` was explicitly supplied).
    pub fn scope_fence_passed(&self) -> bool {
        self.allow_governance_edits
            || !self.violations.iter().any(|v| {
                matches!(
                    v.kind,
                    GovernanceViolationKind::OutOfScopeEdit
                        | GovernanceViolationKind::FrozenPathModified
                )
            })
    }
}

impl EdgeConfidenceSummary {
    pub fn from_counts(resolved: usize, heuristic: usize) -> Self {
        let total = resolved.saturating_add(heuristic);
        let resolved_percentage = resolved
            .saturating_mul(100)
            .checked_div(total)
            .map_or(100, |pct| pct.min(100) as u8);
        Self {
            resolved_edges_in_slice: resolved,
            heuristic_edges_in_slice: heuristic,
            resolved_percentage,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShaclViolation {
    pub focus_node: String,
    pub source_shape: Option<String>,
    pub result_path: Option<String>,
    pub value: Option<String>,
    pub constraint_component: String,
    pub severity: String,
    pub message: String,
}

use crate::plan::EvaluatedPlanOperation;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticGateReport {
    pub passed: bool,
    pub skipped: bool,
    pub shapes_files: Vec<String>,
    pub include_heuristic: bool,
    pub filtered_heuristic_relations: usize,
    pub change_plan_operations: usize,
    pub unsatisfied_plan_operations: Vec<EvaluatedPlanOperation>,
    pub violations: Vec<ShaclViolation>,
    #[serde(default)]
    pub test_evidence_summary: TestEvidenceSummary,
    #[serde(default)]
    pub edge_confidence_summary: EdgeConfidenceSummary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BehavioralCommandResult {
    pub phase: String,
    pub command: String,
    pub passed: bool,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BehavioralGateReport {
    pub passed: bool,
    pub skipped: bool,
    pub trusted: bool,
    pub trust_status: String,
    pub configured_commands: usize,
    pub results: Vec<BehavioralCommandResult>,
    pub error: Option<String>,
}

/// Caches the latest verification summary on the active daemon handle and broadcasts
/// a `verification_completed` WebSocket event to subscribed studio clients.
pub fn cache_and_broadcast_verification(handle: &DaemonHandle, report: &VerificationReport) {
    let mut failed_focus_nodes = BTreeSet::new();
    for v in &report.semantic_gate.violations {
        failed_focus_nodes.insert(v.focus_node.clone());
    }
    for op in &report.semantic_gate.unsatisfied_plan_operations {
        failed_focus_nodes.insert(op.operation_iri.clone());
        for ep in [
            op.target_entity.as_deref(),
            op.realized_by.as_deref(),
            op.resolved_entity_iri.as_deref(),
            op.relation_source.as_deref(),
            op.resolved_source_iri.as_deref(),
            op.relation_target.as_deref(),
            op.resolved_target_iri.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            failed_focus_nodes.insert(ep.to_string());
        }
        for vr in &op.violating_relations {
            failed_focus_nodes.insert(vr.source_iri.clone());
            failed_focus_nodes.insert(vr.target_iri.clone());
        }
    }

    handle.set_cached_verification(CachedVerificationSummary {
        ran: true,
        passed: report.passed,
        governance_passed: report.governance.passed,
        semantic_passed: report.semantic_gate.passed,
        behavioral_passed: report.behavioral_gate.passed,
        failed_focus_nodes,
    });

    handle.broadcast_event(
        "verification_completed",
        serde_json::json!({
            "passed": report.passed,
            "governance_passed": report.governance.passed,
            "semantic_passed": report.semantic_gate.passed,
            "behavioral_passed": report.behavioral_gate.passed,
            "shacl_violation_count": report.semantic_gate.violations.len(),
            "unsatisfied_plan_count": report.semantic_gate.unsatisfied_plan_operations.len(),
        }),
    );
}
