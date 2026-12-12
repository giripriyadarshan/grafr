//! Structured machine- and human-readable verification, trust, and SHACL shape reports.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use grafr_core::config::ConfigError;
use grafr_core::daemon::client::DaemonClientError;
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
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationOptions {
    pub baseline: String,
    pub allow_governance_edits: bool,
    pub include_heuristic: bool,
    pub ci: bool,
    pub extra_actual_ttl: Option<PathBuf>,
}

impl Default for VerificationOptions {
    fn default() -> Self {
        Self {
            baseline: "HEAD".to_string(),
            allow_governance_edits: false,
            include_heuristic: false,
            ci: false,
            extra_actual_ttl: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationReport {
    pub passed: bool,
    pub worktree: PathBuf,
    pub baseline: String,
    pub include_heuristic: bool,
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
