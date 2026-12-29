//! Trusted Behavioral Gate command runner for configured typecheck, lint, test,
//! scoped (`[verification.scoped]`), and plan-linked (`gr:requiredTestCommand`) suites.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Instant;

use grafr_core::config::GrafrConfig;
use grafr_core::iri::{GR_NAMESPACE, RDF_TYPE_IRI, normalize_repo_path};
use grafr_kernel::governance::{
    BehavioralGateDecision, TrustDecision, evaluate_behavioral_gate_decision,
};
use grafr_kernel::scope_fence::normalize_fence_path;
use oxrdf::{NamedOrBlankNode, Term, Triple};

use crate::governance::collect_working_tree_changed_paths;
use crate::report::{BehavioralCommandResult, BehavioralGateReport, VerificationMode, VerifyError};
use crate::trust::{is_command_explicitly_trusted, trust_status};

pub struct BehavioralGateContext<'a> {
    pub mode: VerificationMode,
    pub baseline: &'a str,
    pub actual_triples: &'a [Triple],
    pub required_test_commands: &'a [String],
}

pub fn evaluate_behavioral_gate(worktree_root: &Path) -> Result<BehavioralGateReport, VerifyError> {
    evaluate_behavioral_gate_with_governance(worktree_root, true)
}

pub(crate) fn evaluate_behavioral_gate_with_governance(
    worktree_root: &Path,
    governance_passed: bool,
) -> Result<BehavioralGateReport, VerifyError> {
    let ctx = BehavioralGateContext {
        mode: VerificationMode::Full,
        baseline: "HEAD",
        actual_triples: &[],
        required_test_commands: &[],
    };
    let (report, _) =
        evaluate_behavioral_gate_with_context(worktree_root, governance_passed, &ctx)?;
    Ok(report)
}

pub(crate) type BehavioralCommandOutcomes = BTreeMap<String, Result<bool, String>>;

pub(crate) fn evaluate_behavioral_gate_with_context(
    worktree_root: &Path,
    governance_passed: bool,
    ctx: &BehavioralGateContext<'_>,
) -> Result<(BehavioralGateReport, BehavioralCommandOutcomes), VerifyError> {
    let mut plan_cmd_results: BTreeMap<String, Result<bool, String>> = BTreeMap::new();

    if !governance_passed {
        let decision = evaluate_behavioral_gate_decision(false, 0, true, TrustDecision::Untrusted);
        debug_assert_eq!(decision, BehavioralGateDecision::SkipGovernanceFailed);
        return Ok((
            BehavioralGateReport {
                passed: false,
                skipped: true,
                trusted: false,
                trust_status: "skipped_due_to_governance_failure".to_string(),
                configured_commands: 0,
                results: Vec::new(),
                error: None,
            },
            plan_cmd_results,
        ));
    }

    if ctx.mode == VerificationMode::Fast {
        for cmd in ctx.required_test_commands {
            let trimmed = cmd.trim();
            if !trimmed.is_empty() {
                plan_cmd_results.insert(
                    trimmed.to_string(),
                    Err("Stage 3 skipped in --mode fast".to_string()),
                );
            }
        }
        return Ok((
            BehavioralGateReport {
                passed: true,
                skipped: true,
                trusted: false,
                trust_status: "skipped_fast_mode".to_string(),
                configured_commands: 0,
                results: Vec::new(),
                error: None,
            },
            plan_cmd_results,
        ));
    }

    let config_path = worktree_root.join(".grafr/config.toml");
    let cfg = if config_path.is_file() {
        GrafrConfig::load(&config_path)?
    } else {
        GrafrConfig::default()
    };

    // Validate any `gr:requiredTestCommand` against explicitly trusted `[verification]` /
    // `[verification.scoped]` commands BEFORE considering execution.
    let mut untrusted_plan_cmds = Vec::new();
    let mut required_plan_cmds = Vec::new();
    for raw_cmd in ctx.required_test_commands {
        let trimmed = raw_cmd.trim();
        if trimmed.is_empty() {
            continue;
        }
        if is_command_explicitly_trusted(&cfg.verification, trimmed) {
            required_plan_cmds.push(trimmed.to_string());
        } else {
            untrusted_plan_cmds.push(trimmed.to_string());
            plan_cmd_results.insert(
                trimmed.to_string(),
                Err(format!(
                    "command `{trimmed}` is not explicitly listed in .grafr/config.toml [verification] or [verification.scoped]"
                )),
            );
        }
    }

    if !untrusted_plan_cmds.is_empty() {
        return Ok((
            BehavioralGateReport {
                passed: false,
                skipped: false,
                trusted: false,
                trust_status: "untrusted_plan_command".to_string(),
                configured_commands: untrusted_plan_cmds.len(),
                results: Vec::new(),
                error: Some(format!(
                    "refusing to execute untrusted gr:requiredTestCommand(s) not listed in .grafr/config.toml [verification] or [verification.scoped]: {}",
                    untrusted_plan_cmds.join(", ")
                )),
            },
            plan_cmd_results,
        ));
    }

    let mut ordered_commands: Vec<(&'static str, String)> = Vec::new();
    let mut used_scoped = false;

    if ctx.mode == VerificationMode::Affected && !cfg.verification.scoped.is_empty() {
        let impacted_paths = collect_impacted_paths_for_affected_mode(
            worktree_root,
            ctx.baseline,
            ctx.actual_triples,
        )?;
        let mut seen_scoped = BTreeSet::new();
        for (prefix, cmds) in &cfg.verification.scoped {
            let Some(norm_prefix) = normalize_fence_path(prefix) else {
                continue;
            };
            let matches_prefix = impacted_paths
                .iter()
                .any(|p| p == &norm_prefix || p.starts_with(&format!("{norm_prefix}/")));
            if matches_prefix {
                used_scoped = true;
                for cmd in cmds {
                    let trimmed = cmd.trim();
                    if !trimmed.is_empty() && seen_scoped.insert(trimmed.to_string()) {
                        ordered_commands.push(("scoped", cmd.clone()));
                    }
                }
            }
        }
    }

    if !used_scoped {
        for cmd in &cfg.verification.typecheck {
            if !cmd.trim().is_empty() {
                ordered_commands.push(("typecheck", cmd.clone()));
            }
        }
        for cmd in &cfg.verification.lint {
            if !cmd.trim().is_empty() {
                ordered_commands.push(("lint", cmd.clone()));
            }
        }
        for cmd in &cfg.verification.test {
            if !cmd.trim().is_empty() {
                ordered_commands.push(("test", cmd.clone()));
            }
        }
    }

    // Ensure every explicitly-trusted `gr:requiredTestCommand` executes if not already queued.
    let mut queued_trimmed: BTreeSet<String> = ordered_commands
        .iter()
        .map(|(_, c)| c.trim().to_string())
        .collect();
    for cmd in &required_plan_cmds {
        if queued_trimmed.insert(cmd.clone()) {
            ordered_commands.push(("require_test", cmd.clone()));
        }
    }

    if ordered_commands.is_empty() {
        let decision = evaluate_behavioral_gate_decision(true, 0, true, TrustDecision::Untrusted);
        debug_assert_eq!(decision, BehavioralGateDecision::SkipNoCommands);
        return Ok((
            BehavioralGateReport {
                passed: true,
                skipped: true,
                trusted: false,
                trust_status: "not_required".to_string(),
                configured_commands: 0,
                results: Vec::new(),
                error: None,
            },
            plan_cmd_results,
        ));
    }

    // `trust_status` enforces that the trust ledger resides strictly outside `worktree_root`.
    let trust = trust_status(worktree_root)?;
    let trust_decision = match trust.status.as_str() {
        "trusted" => TrustDecision::Trusted,
        "config_changed" => TrustDecision::ConfigChanged,
        _ => TrustDecision::Untrusted,
    };

    match evaluate_behavioral_gate_decision(
        governance_passed,
        ordered_commands.len(),
        true,
        trust_decision,
    ) {
        BehavioralGateDecision::SkipGovernanceFailed => Ok((
            BehavioralGateReport {
                passed: false,
                skipped: true,
                trusted: false,
                trust_status: "skipped_due_to_governance_failure".to_string(),
                configured_commands: ordered_commands.len(),
                results: Vec::new(),
                error: None,
            },
            plan_cmd_results,
        )),
        BehavioralGateDecision::SkipNoCommands => Ok((
            BehavioralGateReport {
                passed: true,
                skipped: true,
                trusted: false,
                trust_status: "not_required".to_string(),
                configured_commands: 0,
                results: Vec::new(),
                error: None,
            },
            plan_cmd_results,
        )),
        BehavioralGateDecision::DenyLedgerInsideWorktree => {
            for cmd in &required_plan_cmds {
                plan_cmd_results.insert(
                    cmd.clone(),
                    Err("trust ledger path resides inside worktree".to_string()),
                );
            }
            Ok((
                BehavioralGateReport {
                    passed: false,
                    skipped: false,
                    trusted: false,
                    trust_status: trust.status,
                    configured_commands: ordered_commands.len(),
                    results: Vec::new(),
                    error: Some(format!(
                        "refusing to execute {} Behavioral Gate command(s): trust ledger path must reside outside the repository worktree",
                        ordered_commands.len()
                    )),
                },
                plan_cmd_results,
            ))
        }
        BehavioralGateDecision::DenyConfigChanged => {
            for cmd in &required_plan_cmds {
                plan_cmd_results.insert(
                    cmd.clone(),
                    Err("verification config changed since trust was granted".to_string()),
                );
            }
            Ok((
                BehavioralGateReport {
                    passed: false,
                    skipped: false,
                    trusted: false,
                    trust_status: trust.status,
                    configured_commands: ordered_commands.len(),
                    results: Vec::new(),
                    error: Some(format!(
                        "refusing to execute {} Behavioral Gate command(s): [verification] commands in .grafr/config.toml changed since trust was granted; inspect .grafr/config.toml and re-run `grafr trust --yes`",
                        ordered_commands.len()
                    )),
                },
                plan_cmd_results,
            ))
        }
        BehavioralGateDecision::DenyUntrusted => {
            for cmd in &required_plan_cmds {
                plan_cmd_results.insert(
                    cmd.clone(),
                    Err("repository behavioral commands are untrusted".to_string()),
                );
            }
            Ok((
                BehavioralGateReport {
                    passed: false,
                    skipped: false,
                    trusted: false,
                    trust_status: trust.status,
                    configured_commands: ordered_commands.len(),
                    results: Vec::new(),
                    error: Some(format!(
                        "refusing to execute {} Behavioral Gate command(s) in untrusted repository; inspect .grafr/config.toml and run `grafr trust --yes`",
                        ordered_commands.len()
                    )),
                },
                plan_cmd_results,
            ))
        }
        BehavioralGateDecision::Execute => {
            let mut results = Vec::with_capacity(ordered_commands.len());
            let mut outcomes_by_cmd: BTreeMap<String, bool> = BTreeMap::new();

            for (phase, command_str) in &ordered_commands {
                let started = Instant::now();
                let output = spawn_shell_command(worktree_root, command_str)?;
                let duration_ms = started.elapsed().as_millis() as u64;
                let cmd_passed = output.status.success();
                outcomes_by_cmd.insert(command_str.trim().to_string(), cmd_passed);
                results.push(BehavioralCommandResult {
                    phase: (*phase).to_string(),
                    command: command_str.clone(),
                    passed: cmd_passed,
                    exit_code: output.status.code(),
                    stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                    stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
                    duration_ms,
                });
            }

            for cmd in &required_plan_cmds {
                if let Some(&ok) = outcomes_by_cmd.get(cmd) {
                    plan_cmd_results.insert(cmd.clone(), Ok(ok));
                }
            }

            let passed = results.iter().all(|r| r.passed);
            Ok((
                BehavioralGateReport {
                    passed,
                    skipped: false,
                    trusted: true,
                    trust_status: "trusted".to_string(),
                    configured_commands: ordered_commands.len(),
                    results,
                    error: None,
                },
                plan_cmd_results,
            ))
        }
    }
}

fn collect_impacted_paths_for_affected_mode(
    worktree_root: &Path,
    baseline: &str,
    actual_triples: &[Triple],
) -> Result<BTreeSet<String>, VerifyError> {
    let changed_raw = collect_working_tree_changed_paths(worktree_root, Some(baseline))?;
    let mut impacted = BTreeSet::new();
    for p in changed_raw {
        if let Some(norm) = normalize_fence_path(&p) {
            impacted.insert(norm);
        }
    }
    if impacted.is_empty() || actual_triples.is_empty() {
        return Ok(impacted);
    }

    // Build `target_repo_path -> set of verifying test repo paths` from `gr:verifies` edges.
    let p_verifies = format!("{GR_NAMESPACE}verifies");
    let p_repo_path = format!("{GR_NAMESPACE}repoPath");
    let cls_struct_rel = format!("{GR_NAMESPACE}StructuralRelation");
    let p_rel_source = format!("{GR_NAMESPACE}relationSource");
    let p_rel_target = format!("{GR_NAMESPACE}relationTarget");
    let p_rel_kind = format!("{GR_NAMESPACE}relationKind");

    let mut entity_repo_path: BTreeMap<String, String> = BTreeMap::new();
    let mut verifies_edges: Vec<(String, String)> = Vec::new();
    let mut struct_rels: BTreeSet<String> = BTreeSet::new();

    for t in actual_triples {
        let NamedOrBlankNode::NamedNode(ref s) = t.subject else {
            continue;
        };
        let p = t.predicate.as_str();
        if p == RDF_TYPE_IRI
            && let Term::NamedNode(ref o) = t.object
            && o.as_str() == cls_struct_rel
        {
            struct_rels.insert(s.as_str().to_string());
        } else if p == p_repo_path
            && let Term::Literal(ref lit) = t.object
        {
            entity_repo_path.insert(s.as_str().to_string(), normalize_repo_path(lit.value()));
        } else if p == p_verifies
            && let Term::NamedNode(ref o) = t.object
        {
            verifies_edges.push((s.as_str().to_string(), o.as_str().to_string()));
        }
    }

    #[derive(Default)]
    struct RelTmp {
        src: Option<String>,
        dst: Option<String>,
        kind: Option<String>,
    }
    let mut rel_map: BTreeMap<String, RelTmp> = BTreeMap::new();
    for t in actual_triples {
        let NamedOrBlankNode::NamedNode(ref s) = t.subject else {
            continue;
        };
        if !struct_rels.contains(s.as_str()) {
            continue;
        }
        let entry = rel_map.entry(s.as_str().to_string()).or_default();
        let p = t.predicate.as_str();
        if p == p_rel_source {
            if let Term::NamedNode(ref o) = t.object {
                entry.src = Some(o.as_str().to_string());
            }
        } else if p == p_rel_target {
            if let Term::NamedNode(ref o) = t.object {
                entry.dst = Some(o.as_str().to_string());
            }
        } else if p == p_rel_kind
            && let Term::Literal(ref lit) = t.object
        {
            entry.kind = Some(lit.value().to_string());
        }
    }
    for rel in rel_map.into_values() {
        if let (Some(src), Some(dst), Some(kind)) = (rel.src, rel.dst, rel.kind)
            && kind.eq_ignore_ascii_case("verifies")
        {
            verifies_edges.push((src, dst));
        }
    }

    let resolve_path = |iri: &str| -> Option<String> {
        if let Some(rp) = entity_repo_path.get(iri) {
            return Some(rp.clone());
        }
        let rest = iri.strip_prefix("urn:grafr:entity:")?;
        let raw = rest.split('#').next().unwrap_or(rest);
        normalize_fence_path(raw)
    };

    let changed_snapshot: Vec<String> = impacted.iter().cloned().collect();
    for (test_iri, target_iri) in verifies_edges {
        if let Some(target_path) = resolve_path(&target_iri)
            && changed_snapshot
                .iter()
                .any(|c| c == &target_path || target_path.starts_with(&format!("{c}/")))
            && let Some(test_path) = resolve_path(&test_iri)
        {
            impacted.insert(test_path);
        }
    }

    Ok(impacted)
}

fn spawn_shell_command(
    worktree_root: &Path,
    command_str: &str,
) -> Result<std::process::Output, std::io::Error> {
    #[cfg(windows)]
    let mut cmd = {
        let mut c = Command::new("cmd");
        c.args(["/C", command_str]);
        c
    };

    #[cfg(not(windows))]
    let mut cmd = {
        let mut c = Command::new("sh");
        c.args(["-c", command_str]);
        c
    };

    cmd.current_dir(worktree_root).stdin(Stdio::null()).output()
}
