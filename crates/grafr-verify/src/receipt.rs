//! Deterministic CI Verification Receipts (`VerificationReceipt`) and
//! executive-readable Markdown PR Architectural Review Reports (`render_pr_report_markdown`).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::plan::{EvaluatedPlanOperation, PlanOperationKind};
use crate::report::{
    BehavioralCommandResult, EdgeConfidenceSummary, GovernanceViolation, GovernanceViolationKind,
    ShaclViolation, TestEvidenceSummary, VerificationMode, VerificationReport, VerifyError,
};
use crate::shapes::collect_shape_ttl_files;

pub const RECEIPT_SCHEMA_VERSION: &str = "1";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanConvergenceSummary {
    pub total_operations: usize,
    pub satisfied_count: usize,
    pub unsatisfied_count: usize,
    pub unsatisfied_operations: Vec<EvaluatedPlanOperation>,
    pub test_evidence_summary: TestEvidenceSummary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopeFenceSummary {
    pub passed: bool,
    pub violations: Vec<GovernanceViolation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShaclSummary {
    pub passed: bool,
    pub skipped: bool,
    pub shapes_files: Vec<String>,
    pub violation_count: usize,
    pub violations: Vec<ShaclViolation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationReceipt {
    pub schema_version: String,
    pub commit_sha: String,
    pub worktree_clean: bool,
    pub governance_artifact_hashes: BTreeMap<String, String>,
    pub mode: VerificationMode,
    pub plan_convergence: PlanConvergenceSummary,
    pub scope_fence_summary: ScopeFenceSummary,
    pub shacl_summary: ShaclSummary,
    pub edge_confidence_summary: EdgeConfidenceSummary,
    pub behavioral_results: Vec<BehavioralCommandResult>,
    pub overall_passed: bool,
}

/// Lightweight architectural diff summary passed to `render_pr_report_markdown` without
/// coupling `grafr-verify` to `grafr-extract` or `grafr-mcp`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchDiffBrief {
    #[serde(default)]
    pub capabilities_touched: Vec<String>,
    #[serde(default)]
    pub modules_touched: Vec<String>,
    #[serde(default)]
    pub added_entities: Vec<String>,
    #[serde(default)]
    pub modified_entities: Vec<String>,
    #[serde(default)]
    pub removed_entities: Vec<String>,
    #[serde(default)]
    pub endpoints_added: Vec<String>,
    #[serde(default)]
    pub endpoints_modified: Vec<String>,
    #[serde(default)]
    pub endpoints_removed: Vec<String>,
    #[serde(default)]
    pub datastore_contracts: Vec<String>,
    #[serde(default)]
    pub out_of_scope_paths: Vec<String>,
    #[serde(default)]
    pub undocumented_public_entities: Vec<String>,
    #[serde(default)]
    pub newly_drifted_bindings: Vec<String>,
    #[serde(default)]
    pub risk_level: Option<String>,
}

/// Builds a deterministic, reproducible JSON `VerificationReceipt` for CI audit trails.
pub fn build_verification_receipt(
    worktree_root: &Path,
    report: &VerificationReport,
) -> Result<VerificationReceipt, VerifyError> {
    let canonical_root =
        fs::canonicalize(worktree_root).unwrap_or_else(|_| worktree_root.to_path_buf());

    let commit_sha = resolve_head_sha(&canonical_root);
    let worktree_clean = is_worktree_clean(&canonical_root);
    let governance_artifact_hashes = collect_governance_artifact_hashes(&canonical_root)?;

    let total_operations = report.semantic_gate.change_plan_operations;
    let unsatisfied_count = report.semantic_gate.unsatisfied_plan_operations.len();
    let satisfied_count = total_operations.saturating_sub(unsatisfied_count);

    let plan_convergence = PlanConvergenceSummary {
        total_operations,
        satisfied_count,
        unsatisfied_count,
        unsatisfied_operations: report.semantic_gate.unsatisfied_plan_operations.clone(),
        test_evidence_summary: report.test_evidence_summary.clone(),
    };

    let scope_violations: Vec<GovernanceViolation> = report
        .governance
        .violations
        .iter()
        .filter(|v| {
            matches!(
                v.kind,
                GovernanceViolationKind::OutOfScopeEdit
                    | GovernanceViolationKind::FrozenPathModified
            )
        })
        .cloned()
        .collect();

    let scope_fence_summary = ScopeFenceSummary {
        passed: report.scope_fence_passed,
        violations: scope_violations,
    };

    let shacl_summary = ShaclSummary {
        passed: report.semantic_gate.violations.is_empty() && !report.semantic_gate.skipped,
        skipped: report.semantic_gate.skipped,
        shapes_files: report.semantic_gate.shapes_files.clone(),
        violation_count: report.semantic_gate.violations.len(),
        violations: report.semantic_gate.violations.clone(),
    };

    Ok(VerificationReceipt {
        schema_version: RECEIPT_SCHEMA_VERSION.to_string(),
        commit_sha,
        worktree_clean,
        governance_artifact_hashes,
        mode: report.mode,
        plan_convergence,
        scope_fence_summary,
        shacl_summary,
        edge_confidence_summary: report.edge_confidence_summary.clone(),
        behavioral_results: report.behavioral_gate.results.clone(),
        overall_passed: report.passed,
    })
}

fn resolve_head_sha(worktree_root: &Path) -> String {
    let output = Command::new("git")
        .current_dir(worktree_root)
        .args(["rev-parse", "HEAD"])
        .output();
    match output {
        Ok(out) if out.status.success() => {
            let sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if sha.is_empty() {
                "HEAD".to_string()
            } else {
                sha
            }
        }
        _ => "HEAD".to_string(),
    }
}

fn is_worktree_clean(worktree_root: &Path) -> bool {
    let output = Command::new("git")
        .current_dir(worktree_root)
        .args(["status", "--porcelain"])
        .output();
    match output {
        Ok(out) if out.status.success() => String::from_utf8_lossy(&out.stdout).trim().is_empty(),
        _ => false,
    }
}

fn collect_governance_artifact_hashes(
    worktree_root: &Path,
) -> Result<BTreeMap<String, String>, VerifyError> {
    let mut hashes = BTreeMap::new();

    for rel in [
        ".grafr/config.toml",
        ".grafr/ontology.ttl",
        ".grafr/desired.trig",
    ] {
        let abs = worktree_root.join(rel);
        if abs.is_file() {
            let bytes = fs::read(&abs)?;
            let digest = format!("blake3:{}", blake3::hash(&bytes).to_hex());
            hashes.insert(rel.to_string(), digest);
        }
    }

    let shapes_dir = worktree_root.join(".grafr/shapes");
    let shape_files = collect_shape_ttl_files(&shapes_dir)?;
    for path in shape_files {
        let rel = path
            .strip_prefix(worktree_root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        let bytes = fs::read(&path)?;
        let digest = format!("blake3:{}", blake3::hash(&bytes).to_hex());
        hashes.insert(rel, digest);
    }

    Ok(hashes)
}

/// Renders an executive-readable Markdown PR Architectural Review report.
pub fn render_pr_report_markdown(
    report: &VerificationReport,
    diff_summary: Option<&ArchDiffBrief>,
) -> String {
    let verdict = if report.passed { "PASSED" } else { "BLOCKED" };
    let verdict_badge = if report.passed {
        "**PASSED**"
    } else {
        "**BLOCKED**"
    };
    let mode_label = match report.mode {
        VerificationMode::Fast => "fast",
        VerificationMode::Affected => "affected",
        VerificationMode::Full => "full",
    };

    let risk_level = derive_risk_level(report, diff_summary);

    let mut out = String::new();
    out.push_str("## Grafr Architectural Verification Report\n\n");
    out.push_str(&format!("- **Verdict:** {verdict_badge} (`{verdict}`)\n"));
    out.push_str(&format!("- **Verification Mode:** `{mode_label}`\n"));
    out.push_str(&format!("- **Baseline:** `{}`\n", report.baseline));
    out.push_str(&format!("- **Blast Radius / Risk:** `{risk_level}`\n"));
    out.push_str(&format!(
        "- **Edge Confidence:** {}% Resolved ({} resolved, {} heuristic)\n\n",
        report.edge_confidence_summary.resolved_percentage,
        report.edge_confidence_summary.resolved_edges_in_slice,
        report.edge_confidence_summary.heuristic_edges_in_slice
    ));

    // Capabilities & Modules / Architectural Diff
    out.push_str("### Architectural Scope & Changes\n\n");
    if let Some(diff) = diff_summary {
        if !diff.capabilities_touched.is_empty() {
            out.push_str(&format!(
                "- **Capabilities Touched ({}):** {}\n",
                diff.capabilities_touched.len(),
                diff.capabilities_touched.join(", ")
            ));
        } else {
            out.push_str("- **Capabilities Touched:** None\n");
        }
        if !diff.modules_touched.is_empty() {
            out.push_str(&format!(
                "- **Modules Touched ({}):** {}\n",
                diff.modules_touched.len(),
                diff.modules_touched
                    .iter()
                    .map(|m| format!("`{m}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        } else {
            out.push_str("- **Modules Touched:** None\n");
        }
        out.push_str(&format!(
            "- **Entity Summary:** +{} added, ~{} modified, -{} removed\n",
            diff.added_entities.len(),
            diff.modified_entities.len(),
            diff.removed_entities.len()
        ));
        if !diff.added_entities.is_empty() {
            out.push_str("  - **Added Entities:** ");
            out.push_str(&diff.added_entities.join(", "));
            out.push('\n');
        }
        if !diff.modified_entities.is_empty() {
            out.push_str("  - **Interface Changed:** ");
            out.push_str(&diff.modified_entities.join(", "));
            out.push('\n');
        }
        if !diff.removed_entities.is_empty() {
            out.push_str("  - **Removed Entities:** ");
            out.push_str(&diff.removed_entities.join(", "));
            out.push('\n');
        }
        if !diff.endpoints_added.is_empty()
            || !diff.endpoints_modified.is_empty()
            || !diff.endpoints_removed.is_empty()
        {
            out.push_str(&format!(
                "- **API Endpoints:** +{} added, ~{} modified, -{} removed\n",
                diff.endpoints_added.len(),
                diff.endpoints_modified.len(),
                diff.endpoints_removed.len()
            ));
        }
        if !diff.datastore_contracts.is_empty() {
            out.push_str(&format!(
                "- **DataStore & Contract Links:** {}\n",
                diff.datastore_contracts.join(", ")
            ));
        }
    } else {
        let derived = derive_brief_from_report(report);
        if derived.capabilities.is_empty() && derived.modules.is_empty() {
            out.push_str("- No structural diff metadata captured for this run.\n");
        } else {
            if !derived.capabilities.is_empty() {
                out.push_str(&format!(
                    "- **Capabilities Referenced ({}):** {}\n",
                    derived.capabilities.len(),
                    derived.capabilities.join(", ")
                ));
            }
            if !derived.modules.is_empty() {
                out.push_str(&format!(
                    "- **Modules Referenced ({}):** {}\n",
                    derived.modules.len(),
                    derived
                        .modules
                        .iter()
                        .map(|m| format!("`{m}`"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
        }
    }
    out.push('\n');

    // Change Plan Convergence & Scope Fence
    let total_ops = report.semantic_gate.change_plan_operations;
    let unsatisfied_ops = &report.semantic_gate.unsatisfied_plan_operations;
    let satisfied_ops = total_ops.saturating_sub(unsatisfied_ops.len());
    out.push_str("### Change Plan Convergence & Scope Fence\n\n");
    out.push_str(&format!(
        "- **Scope Fence:** {}\n",
        if report.scope_fence_passed {
            "PASSED (all changes within authorized scope)"
        } else {
            "BLOCKED (edits touched out-of-scope or frozen paths)"
        }
    ));
    if !report.governance.passed {
        out.push_str(&format!(
            "- **Governance Integrity:** BLOCKED ({} violation(s))\n",
            report.governance.violations.len()
        ));
        for v in &report.governance.violations {
            out.push_str(&format!("  - `{}` ({:?}): {}\n", v.path, v.kind, v.message));
        }
    } else {
        out.push_str("- **Governance Integrity:** PASSED\n");
    }
    if total_ops == 0 && unsatisfied_ops.is_empty() {
        out.push_str("- **Change Plan:** Empty at rest (0 active operations)\n");
    } else {
        out.push_str(&format!(
            "- **Change Plan Convergence:** {satisfied_ops}/{total_ops} operations satisfied ({} pending)\n",
            unsatisfied_ops.len()
        ));
        for op in unsatisfied_ops {
            out.push_str(&format!(
                "  - [Pending] `{}` ({:?}): {}\n",
                humanize_iri(&op.operation_iri),
                op.kind,
                sanitize_iris_in_text(&op.message)
            ));
        }
    }
    out.push('\n');

    // Standing Guardrails (SHACL)
    out.push_str("### Standing Guardrails (SHACL)\n\n");
    if report.semantic_gate.skipped {
        out.push_str("- Skipped due to Stage 1 Governance failure.\n\n");
    } else if report.semantic_gate.violations.is_empty() {
        out.push_str(&format!(
            "- **PASSED** — 0 violations across {} shape file(s).\n\n",
            report.semantic_gate.shapes_files.len()
        ));
    } else {
        out.push_str(&format!(
            "- **BLOCKED** — {} architectural guardrail violation(s):\n",
            report.semantic_gate.violations.len()
        ));
        for v in &report.semantic_gate.violations {
            let focus = humanize_iri(&v.focus_node);
            let msg = sanitize_iris_in_text(&v.message);
            out.push_str(&format!(
                "  - **{focus}** (`{}`): {msg}\n",
                v.constraint_component
            ));
        }
        out.push('\n');
    }

    // Semantic Drift & Undocumented Public Entity warnings
    if let Some(diff) = diff_summary
        && (!diff.undocumented_public_entities.is_empty()
            || !diff.newly_drifted_bindings.is_empty()
            || !diff.out_of_scope_paths.is_empty())
    {
        out.push_str("### Semantic Drift & Undocumented Additions\n\n");
        if !diff.out_of_scope_paths.is_empty() {
            out.push_str(&format!(
                "- **Out-of-Scope Paths:** {}\n",
                diff.out_of_scope_paths
                    .iter()
                    .map(|p| format!("`{p}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if !diff.undocumented_public_entities.is_empty() {
            out.push_str(&format!(
                "- **Undocumented Public Entities ({}):** {}\n",
                diff.undocumented_public_entities.len(),
                diff.undocumented_public_entities.join(", ")
            ));
        }
        if !diff.newly_drifted_bindings.is_empty() {
            out.push_str(&format!(
                "- **Newly Drifted Semantic Bindings ({}):** {}\n",
                diff.newly_drifted_bindings.len(),
                diff.newly_drifted_bindings.join(", ")
            ));
        }
        out.push('\n');
    }

    // Test Evidence & Behavioral Gate Summary Table
    out.push_str("### Test Evidence & Behavioral Gate\n\n");
    out.push_str(&format!(
        "- **Test Evidence:** {} verified with test, {} verified with contract, {} advisory without evidence ({}/{} `RequireTest` satisfied)\n",
        report.test_evidence_summary.verified_with_test,
        report.test_evidence_summary.verified_with_contract,
        report.test_evidence_summary.advisory_no_evidence,
        report.test_evidence_summary.require_test_satisfied,
        report.test_evidence_summary.require_test_total
    ));
    out.push_str(&format!(
        "- **Behavioral Gate Status:** {} (`{}`)\n\n",
        if report.behavioral_gate.passed {
            "PASSED"
        } else if report.behavioral_gate.skipped {
            "SKIPPED"
        } else {
            "BLOCKED"
        },
        report.behavioral_gate.trust_status
    ));

    if let Some(ref err) = report.behavioral_gate.error {
        out.push_str(&format!("- **Behavioral Error:** {err}\n\n"));
    }

    if !report.behavioral_gate.results.is_empty() {
        out.push_str("| Phase | Command | Status | Exit | Duration (ms) |\n");
        out.push_str("| :--- | :--- | :--- | :--- | ---: |\n");
        for res in &report.behavioral_gate.results {
            let status = if res.passed { "PASS" } else { "FAIL" };
            let exit = res
                .exit_code
                .map_or_else(|| "-".to_string(), |c| c.to_string());
            let cmd = res.command.replace('|', "\\|");
            out.push_str(&format!(
                "| {} | `{}` | {} | {} | {} |\n",
                res.phase, cmd, status, exit, res.duration_ms
            ));
        }
        out.push('\n');
    }

    out.trim_end().to_string()
}

fn derive_risk_level(report: &VerificationReport, diff_summary: Option<&ArchDiffBrief>) -> String {
    if let Some(diff) = diff_summary
        && let Some(ref rl) = diff.risk_level
    {
        return rl.clone();
    }
    if !report.scope_fence_passed
        || !report.governance.passed
        || !report.semantic_gate.violations.is_empty()
    {
        return "high".to_string();
    }
    if let Some(diff) = diff_summary {
        if !diff.out_of_scope_paths.is_empty() || !diff.endpoints_removed.is_empty() {
            return "high".to_string();
        }
        if !diff.endpoints_modified.is_empty()
            || !diff.endpoints_added.is_empty()
            || diff.capabilities_touched.len() >= 2
        {
            return "medium".to_string();
        }
    }
    if !report.semantic_gate.unsatisfied_plan_operations.is_empty()
        || report.edge_confidence_summary.heuristic_edges_in_slice > 0
    {
        return "medium".to_string();
    }
    "low".to_string()
}

struct DerivedReportBrief {
    capabilities: Vec<String>,
    modules: Vec<String>,
}

fn derive_brief_from_report(report: &VerificationReport) -> DerivedReportBrief {
    let mut caps = BTreeSet::new();
    let mut mods = BTreeSet::new();

    for op in &report.semantic_gate.unsatisfied_plan_operations {
        if let Some(ref c) = op.bound_concept {
            caps.insert(humanize_iri(c));
        }
        if let Some(ref rp) = op.repo_path {
            mods.insert(rp.clone());
        }
        for ep in [
            op.target_entity.as_deref(),
            op.resolved_entity_iri.as_deref(),
            op.relation_source.as_deref(),
            op.resolved_source_iri.as_deref(),
            op.relation_target.as_deref(),
            op.resolved_target_iri.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            if let Some(rest) = ep.strip_prefix("urn:grafr:entity:") {
                let p = rest.split('#').next().unwrap_or(rest).trim();
                if !p.is_empty() {
                    mods.insert(p.to_string());
                }
            }
        }
        if op.kind == PlanOperationKind::ScopeFence {
            for p in &op.allowed_prefixes {
                mods.insert(p.clone());
            }
        }
    }

    for v in &report.semantic_gate.violations {
        if let Some(rest) = v.focus_node.strip_prefix("urn:grafr:entity:") {
            let p = rest.split('#').next().unwrap_or(rest).trim();
            if !p.is_empty() {
                mods.insert(p.to_string());
            }
        }
    }

    DerivedReportBrief {
        capabilities: caps.into_iter().collect(),
        modules: mods.into_iter().collect(),
    }
}

pub fn humanize_iri(iri: &str) -> String {
    if let Some(rest) = iri.strip_prefix("urn:grafr:entity:") {
        if let Some((path, sym)) = rest.split_once('#') {
            return format!("{sym} ({path})");
        }
        return rest.to_string();
    }
    if let Some(rest) = iri.strip_prefix("urn:grafr:concept:") {
        return rest
            .split(['-', '_'])
            .filter(|s| !s.is_empty())
            .map(|w| {
                let mut ch = w.chars();
                match ch.next() {
                    Some(first) => format!("{}{}", first.to_uppercase(), ch.as_str()),
                    None => String::new(),
                }
            })
            .collect::<Vec<_>>()
            .join(" ");
    }
    if let Some(rest) = iri.strip_prefix("urn:grafr:ext:") {
        return rest.replace('#', "::");
    }
    if let Some(rest) = iri.strip_prefix("urn:grafr:plan:") {
        return rest.to_string();
    }
    iri.rsplit(['#', '/']).next().unwrap_or(iri).to_string()
}

fn sanitize_iris_in_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(idx) = rest.find("urn:grafr:") {
        out.push_str(&rest[..idx]);
        let after = &rest[idx..];
        let end = after
            .find(|c: char| c.is_whitespace() || matches!(c, '\'' | '"' | '>' | ')' | ',' | ';'))
            .unwrap_or(after.len());
        let urn = &after[..end];
        out.push_str(&humanize_iri(urn));
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::{
        BehavioralGateReport, GovernanceReport, SemanticGateReport, VerificationOptions,
    };
    use std::path::PathBuf;

    fn sample_report(passed: bool) -> VerificationReport {
        VerificationReport {
            passed,
            worktree: PathBuf::from("/tmp/demo"),
            baseline: "HEAD".to_string(),
            include_heuristic: false,
            mode: VerificationMode::Full,
            scope_fence_passed: passed,
            test_evidence_summary: TestEvidenceSummary {
                verified_with_test: 2,
                verified_with_contract: 1,
                advisory_no_evidence: 0,
                require_test_total: 1,
                require_test_satisfied: usize::from(passed),
            },
            edge_confidence_summary: EdgeConfidenceSummary::from_counts(8, 2),
            governance: GovernanceReport {
                passed,
                baseline: "HEAD".to_string(),
                allow_governance_edits: false,
                authorized_realized_by_count: 0,
                violations: if passed {
                    Vec::new()
                } else {
                    vec![GovernanceViolation {
                        path: "src/secret.rs".to_string(),
                        kind: GovernanceViolationKind::OutOfScopeEdit,
                        message: "edited outside scope".to_string(),
                    }]
                },
            },
            semantic_gate: SemanticGateReport {
                passed,
                skipped: false,
                shapes_files: vec![".grafr/shapes/architecture.shacl.ttl".to_string()],
                include_heuristic: false,
                filtered_heuristic_relations: 0,
                change_plan_operations: 1,
                unsatisfied_plan_operations: Vec::new(),
                violations: if passed {
                    Vec::new()
                } else {
                    vec![ShaclViolation {
                        focus_node: "urn:grafr:entity:src/domain/order.rs#save".to_string(),
                        source_shape: None,
                        result_path: None,
                        value: None,
                        constraint_component: "SPARQLConstraintComponent".to_string(),
                        severity: "Violation".to_string(),
                        message: "Forbidden dependency from urn:grafr:entity:src/domain/order.rs#save to urn:grafr:entity:src/infra/pg.rs#insert".to_string(),
                    }]
                },
                test_evidence_summary: TestEvidenceSummary::default(),
                edge_confidence_summary: EdgeConfidenceSummary::from_counts(8, 2),
            },
            behavioral_gate: BehavioralGateReport {
                passed,
                skipped: false,
                trusted: true,
                trust_status: "trusted".to_string(),
                configured_commands: 1,
                results: vec![BehavioralCommandResult {
                    phase: "test".to_string(),
                    command: "cargo test".to_string(),
                    passed,
                    exit_code: Some(if passed { 0 } else { 101 }),
                    stdout: String::new(),
                    stderr: String::new(),
                    duration_ms: 420,
                }],
                error: None,
            },
        }
    }

    #[test]
    fn build_verification_receipt_collects_governance_hashes_deterministically() {
        let dir = tempfile::tempdir().unwrap();
        let grafr = dir.path().join(".grafr");
        fs::create_dir_all(grafr.join("shapes")).unwrap();
        fs::write(grafr.join("config.toml"), "[project]\nname = \"demo\"\n").unwrap();
        fs::write(grafr.join("ontology.ttl"), "# ontology\n").unwrap();
        fs::write(grafr.join("shapes/architecture.shacl.ttl"), "# shapes\n").unwrap();
        fs::write(grafr.join("desired.trig"), "# desired\n").unwrap();

        let report = sample_report(true);
        let receipt = build_verification_receipt(dir.path(), &report).unwrap();
        assert_eq!(receipt.schema_version, "1");
        assert!(receipt.overall_passed);
        assert_eq!(receipt.edge_confidence_summary.resolved_percentage, 80);
        assert_eq!(receipt.governance_artifact_hashes.len(), 4);
        assert!(receipt.governance_artifact_hashes[".grafr/config.toml"].starts_with("blake3:"));
        assert!(
            receipt.governance_artifact_hashes[".grafr/shapes/architecture.shacl.ttl"]
                .starts_with("blake3:")
        );
    }

    #[test]
    fn render_pr_report_markdown_renders_verdict_diff_guardrails_and_behavioral_table() {
        let report = sample_report(false);
        let brief = ArchDiffBrief {
            capabilities_touched: vec!["Order Management".to_string()],
            modules_touched: vec!["src/domain/order.rs".to_string()],
            added_entities: vec!["Callable `save` (src/domain/order.rs)".to_string()],
            endpoints_added: vec!["Endpoint `POST /orders`".to_string()],
            datastore_contracts: vec!["writesTo orders".to_string()],
            out_of_scope_paths: vec!["src/secret.rs".to_string()],
            risk_level: Some("high".to_string()),
            ..ArchDiffBrief::default()
        };

        let md = render_pr_report_markdown(&report, Some(&brief));
        assert!(md.contains("**BLOCKED**"));
        assert!(md.contains("80% Resolved"));
        assert!(md.contains("Order Management"));
        assert!(md.contains("save (src/domain/order.rs)"));
        assert!(!md.contains("urn:grafr:entity:"));
        assert!(md.contains("| test | `cargo test` | FAIL | 101 | 420 |"));
        let _ = VerificationOptions::default();
    }
}
