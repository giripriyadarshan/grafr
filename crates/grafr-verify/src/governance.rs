//! Governance Artifact tamper detection against `HEAD` or an explicit baseline revision.
//!
//! Protected Governance Artifacts:
//! - `.grafr/ontology.ttl`
//! - `.grafr/config.toml`
//! - `.grafr/shapes/**`
//! - `.grafr/desired.trig` (strictly protecting Change Plan requirements while permitting
//!   authorized `gr:realizedBy` bindings on baseline `gr:RequireEntity` operations)

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::Command;

use grafr_core::iri::{DESIRED_GRAPH_IRI, GR_NAMESPACE, RDF_TYPE_IRI, canonical_prefixes};
use grafr_core::rdf::{RdfError, cmp_quads, parse_canonical_trig, serialize_canonical_trig};
use grafr_kernel::governance::{
    DesiredDeltaRejection, QuadRefView, is_valid_realized_by_binding,
    verify_desired_plan_quads_delta,
};
use oxrdf::{GraphName, NamedOrBlankNode, Quad, Term};

use crate::report::{GovernanceReport, GovernanceViolation, GovernanceViolationKind, VerifyError};

const PROTECTED_SINGLE_FILES: [&str; 3] = [
    ".grafr/config.toml",
    ".grafr/desired.trig",
    ".grafr/ontology.ttl",
];
const PROTECTED_SHAPES_DIR: &str = ".grafr/shapes";

/// Computes a deterministic `blake3:<64-hex>` digest over all protected Governance Artifacts
/// (`.grafr/config.toml`, `.grafr/ontology.ttl`, `.grafr/shapes/**`, and `.grafr/desired.trig`
/// excluding valid `gr:realizedBy` quads on `gr:RequireEntity` operations).
pub fn compute_governance_baseline_hash(worktree_root: &Path) -> Result<String, VerifyError> {
    if !worktree_root.join(".grafr/ontology.ttl").is_file() {
        return Err(VerifyError::NotInitialized(
            worktree_root.display().to_string(),
        ));
    }
    let (digest, _) =
        compute_working_governance_digest(worktree_root).map_err(|err| match err {
            WorkingDigestError::Verify(e) => e,
            WorkingDigestError::DesiredPlan(v) => VerifyError::InvalidPlan(v.message),
        })?;
    Ok(digest)
}

pub fn evaluate_governance_integrity(
    worktree_root: &Path,
    baseline: &str,
    allow_governance_edits: bool,
) -> Result<GovernanceReport, VerifyError> {
    if let Some(expected_hex) = baseline.strip_prefix("blake3:") {
        return evaluate_blake3_governance_baseline(
            worktree_root,
            baseline,
            expected_hex,
            allow_governance_edits,
        );
    }

    let resolved_rev = match resolve_git_commit(worktree_root, baseline) {
        Ok(sha) => sha,
        Err(msg) => {
            let violation = GovernanceViolation {
                path: ".grafr".to_string(),
                kind: GovernanceViolationKind::InvalidBaseline,
                message: msg,
            };
            return Ok(GovernanceReport {
                passed: allow_governance_edits,
                baseline: baseline.to_string(),
                allow_governance_edits,
                authorized_realized_by_count: 0,
                violations: vec![violation],
            });
        }
    };

    let baseline_paths = list_baseline_governance_paths(worktree_root, &resolved_rev)?;
    let working_paths = list_working_governance_paths(worktree_root)?;

    let mut all_paths = BTreeSet::new();
    all_paths.extend(baseline_paths.iter().cloned());
    all_paths.extend(working_paths.iter().cloned());

    let mut violations = Vec::new();
    let mut authorized_realized_by_count = 0usize;

    for rel_path in all_paths {
        let in_base = baseline_paths.contains(&rel_path);
        let in_work = working_paths.contains(&rel_path);

        match (in_base, in_work) {
            (true, false) => {
                violations.push(GovernanceViolation {
                    path: rel_path.clone(),
                    kind: GovernanceViolationKind::Deleted,
                    message: format!(
                        "protected Governance Artifact '{rel_path}' was deleted relative to baseline '{baseline}'"
                    ),
                });
            }
            (false, true) => {
                violations.push(GovernanceViolation {
                    path: rel_path.clone(),
                    kind: GovernanceViolationKind::Added,
                    message: format!(
                        "uncommitted or unauthorized Governance Artifact '{rel_path}' added relative to baseline '{baseline}'"
                    ),
                });
            }
            (true, true) => {
                let base_bytes = read_git_blob(worktree_root, &resolved_rev, &rel_path)?;
                let work_bytes = fs::read(worktree_root.join(&rel_path))?;

                if base_bytes == work_bytes {
                    continue;
                }

                if rel_path == ".grafr/desired.trig" {
                    match verify_desired_plan_delta(&base_bytes, &work_bytes, baseline) {
                        Ok(added_bindings) => {
                            authorized_realized_by_count += added_bindings;
                        }
                        Err(violation) => violations.push(violation),
                    }
                } else {
                    violations.push(GovernanceViolation {
                        path: rel_path.clone(),
                        kind: GovernanceViolationKind::Modified,
                        message: format!(
                            "protected Governance Artifact '{rel_path}' has unauthorized modifications relative to baseline '{baseline}'"
                        ),
                    });
                }
            }
            (false, false) => {}
        }
    }

    let passed = allow_governance_edits || violations.is_empty();

    Ok(GovernanceReport {
        passed,
        baseline: baseline.to_string(),
        allow_governance_edits,
        authorized_realized_by_count,
        violations,
    })
}

fn verify_desired_plan_delta(
    base_bytes: &[u8],
    work_bytes: &[u8],
    baseline: &str,
) -> Result<usize, GovernanceViolation> {
    let base_raw = std::str::from_utf8(base_bytes).map_err(|_| GovernanceViolation {
        path: ".grafr/desired.trig".to_string(),
        kind: GovernanceViolationKind::ParseError,
        message: format!("baseline '{baseline}' .grafr/desired.trig is not valid UTF-8"),
    })?;
    let work_raw = std::str::from_utf8(work_bytes).map_err(|_| GovernanceViolation {
        path: ".grafr/desired.trig".to_string(),
        kind: GovernanceViolationKind::ParseError,
        message: "working-tree .grafr/desired.trig is not valid UTF-8".to_string(),
    })?;

    let mut base_quads =
        parse_canonical_trig(base_raw, "baseline .grafr/desired.trig").map_err(|err| {
            GovernanceViolation {
                path: ".grafr/desired.trig".to_string(),
                kind: GovernanceViolationKind::ParseError,
                message: format!("failed parsing baseline .grafr/desired.trig: {err}"),
            }
        })?;
    let mut work_quads = parse_canonical_trig(work_raw, "working-tree .grafr/desired.trig")
        .map_err(|err| GovernanceViolation {
            path: ".grafr/desired.trig".to_string(),
            kind: GovernanceViolationKind::ParseError,
            message: format!("failed parsing working-tree .grafr/desired.trig: {err}"),
        })?;

    base_quads.sort_by(cmp_quads);
    base_quads.dedup();
    work_quads.sort_by(cmp_quads);
    work_quads.dedup();

    let baseline_require_entities = collect_desired_require_entities(&base_quads);
    let base_pairs: Vec<(&Quad, QuadRefView<'_>)> =
        base_quads.iter().map(|q| (q, quad_to_view(q))).collect();
    let work_pairs: Vec<(&Quad, QuadRefView<'_>)> =
        work_quads.iter().map(|q| (q, quad_to_view(q))).collect();

    verify_desired_plan_quads_delta(&base_pairs, &work_pairs, &baseline_require_entities)
        .map_err(|rejection| map_desired_delta_rejection(rejection, &work_quads, baseline))
}

fn map_desired_delta_rejection(
    rejection: DesiredDeltaRejection,
    work_quads: &[Quad],
    baseline: &str,
) -> GovernanceViolation {
    let message = match rejection {
        DesiredDeltaRejection::ProtectedRequirementsModified => format!(
            "protected Change Plan requirements in '.grafr/desired.trig' were modified or deleted relative to baseline '{baseline}' (only gr:realizedBy bindings on baseline gr:RequireEntity operations are permitted)"
        ),
        DesiredDeltaRejection::UnauthorizedRealizedBy { index } => format!(
            "unauthorized gr:realizedBy quad '{}' in '.grafr/desired.trig': subject must be an existing baseline gr:RequireEntity in <{DESIRED_GRAPH_IRI}> and object must be a distinct concrete CodeEntity IRI",
            work_quads[index]
        ),
        DesiredDeltaRejection::DuplicateRealizedBySubject { subject } => format!(
            "duplicate gr:realizedBy binding for gr:RequireEntity '{subject}' in '.grafr/desired.trig': at most one binding per operation is permitted"
        ),
    };
    GovernanceViolation {
        path: ".grafr/desired.trig".to_string(),
        kind: GovernanceViolationKind::UnauthorizedPlanEdit,
        message,
    }
}

enum WorkingDigestError {
    Verify(VerifyError),
    DesiredPlan(GovernanceViolation),
}

impl From<std::io::Error> for WorkingDigestError {
    fn from(err: std::io::Error) -> Self {
        Self::Verify(VerifyError::Io(err))
    }
}

impl From<RdfError> for WorkingDigestError {
    fn from(err: RdfError) -> Self {
        Self::Verify(VerifyError::Rdf(err))
    }
}

impl From<VerifyError> for WorkingDigestError {
    fn from(err: VerifyError) -> Self {
        Self::Verify(err)
    }
}

fn evaluate_blake3_governance_baseline(
    worktree_root: &Path,
    baseline: &str,
    expected_hex: &str,
    allow_governance_edits: bool,
) -> Result<GovernanceReport, VerifyError> {
    if expected_hex.len() != 64 || !expected_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(GovernanceReport {
            passed: allow_governance_edits,
            baseline: baseline.to_string(),
            allow_governance_edits,
            authorized_realized_by_count: 0,
            violations: vec![GovernanceViolation {
                path: ".grafr".to_string(),
                kind: GovernanceViolationKind::InvalidBaseline,
                message: format!(
                    "invalid blake3 governance baseline '{baseline}': expected 'blake3:<64-hex>'"
                ),
            }],
        });
    }

    let (actual_hash, authorized_realized_by_count) =
        match compute_working_governance_digest(worktree_root) {
            Ok(res) => res,
            Err(WorkingDigestError::DesiredPlan(violation)) => {
                return Ok(GovernanceReport {
                    passed: allow_governance_edits,
                    baseline: baseline.to_string(),
                    allow_governance_edits,
                    authorized_realized_by_count: 0,
                    violations: vec![violation],
                });
            }
            Err(WorkingDigestError::Verify(VerifyError::Rdf(err))) => {
                return Ok(GovernanceReport {
                    passed: allow_governance_edits,
                    baseline: baseline.to_string(),
                    allow_governance_edits,
                    authorized_realized_by_count: 0,
                    violations: vec![GovernanceViolation {
                        path: ".grafr/desired.trig".to_string(),
                        kind: GovernanceViolationKind::ParseError,
                        message: format!("failed parsing working-tree .grafr/desired.trig: {err}"),
                    }],
                });
            }
            Err(WorkingDigestError::Verify(err)) => return Err(err),
        };

    if actual_hash.eq_ignore_ascii_case(baseline) {
        return Ok(GovernanceReport {
            passed: true,
            baseline: baseline.to_string(),
            allow_governance_edits,
            authorized_realized_by_count,
            violations: Vec::new(),
        });
    }

    Ok(GovernanceReport {
        passed: allow_governance_edits,
        baseline: baseline.to_string(),
        allow_governance_edits,
        authorized_realized_by_count,
        violations: vec![GovernanceViolation {
            path: ".grafr".to_string(),
            kind: GovernanceViolationKind::Modified,
            message: format!(
                "working-tree Governance Artifacts digest '{actual_hash}' does not match baseline '{baseline}'"
            ),
        }],
    })
}

fn compute_working_governance_digest(
    worktree_root: &Path,
) -> Result<(String, usize), WorkingDigestError> {
    let working_paths = list_working_governance_paths(worktree_root)?;
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"grafr:governance-baseline:v1\0");
    hasher.update(&(working_paths.len() as u64).to_le_bytes());

    let mut valid_realized_by_count = 0usize;
    let prefixes = canonical_prefixes();

    for rel_path in &working_paths {
        hasher.update(&(rel_path.len() as u64).to_le_bytes());
        hasher.update(rel_path.as_bytes());
        hasher.update(b"\0");

        let raw_bytes = fs::read(worktree_root.join(rel_path))?;
        if rel_path == ".grafr/desired.trig" {
            let raw_str = std::str::from_utf8(&raw_bytes).map_err(|_| RdfError::Parse {
                context: ".grafr/desired.trig".to_string(),
                message: "working-tree .grafr/desired.trig is not valid UTF-8".to_string(),
            })?;
            let mut quads = parse_canonical_trig(raw_str, ".grafr/desired.trig")?;
            quads.sort_by(cmp_quads);
            quads.dedup();
            let require_entities = collect_desired_require_entities(&quads);
            let protected_quads: Vec<Quad> = quads
                .iter()
                .filter(|q| !is_valid_realized_by_quad(q, &require_entities))
                .cloned()
                .collect();
            let protected_pairs: Vec<(&Quad, QuadRefView<'_>)> = protected_quads
                .iter()
                .map(|q| (q, quad_to_view(q)))
                .collect();
            let all_pairs: Vec<(&Quad, QuadRefView<'_>)> =
                quads.iter().map(|q| (q, quad_to_view(q))).collect();
            let binding_count =
                verify_desired_plan_quads_delta(&protected_pairs, &all_pairs, &require_entities)
                    .map_err(|rejection| {
                        WorkingDigestError::DesiredPlan(map_desired_delta_rejection(
                            rejection, &quads, "blake3",
                        ))
                    })?;
            valid_realized_by_count += binding_count;
            let canonical_desired = serialize_canonical_trig(&protected_quads, &prefixes)?;
            let desired_bytes = canonical_desired.as_bytes();
            hasher.update(&(desired_bytes.len() as u64).to_le_bytes());
            hasher.update(desired_bytes);
        } else {
            hasher.update(&(raw_bytes.len() as u64).to_le_bytes());
            hasher.update(&raw_bytes);
        }
    }

    Ok((
        format!("blake3:{}", hasher.finalize().to_hex()),
        valid_realized_by_count,
    ))
}

fn quad_to_view(q: &Quad) -> QuadRefView<'_> {
    let graph_iri = match &q.graph_name {
        GraphName::NamedNode(n) => Some(n.as_str()),
        GraphName::DefaultGraph | GraphName::BlankNode(_) => None,
    };
    let subject_iri = match &q.subject {
        NamedOrBlankNode::NamedNode(n) => Some(n.as_str()),
        NamedOrBlankNode::BlankNode(_) => None,
    };
    let object_iri = match &q.object {
        Term::NamedNode(n) => Some(n.as_str()),
        Term::BlankNode(_) | Term::Literal(_) => None,
    };
    QuadRefView {
        graph_iri,
        subject_iri,
        predicate_iri: q.predicate.as_str(),
        object_iri,
    }
}

fn collect_desired_require_entities(quads: &[Quad]) -> BTreeSet<String> {
    let require_entity_cls = format!("{GR_NAMESPACE}RequireEntity");
    quads
        .iter()
        .filter_map(|q| {
            if q.predicate.as_str() == RDF_TYPE_IRI
                && let (
                    GraphName::NamedNode(g),
                    NamedOrBlankNode::NamedNode(subj),
                    Term::NamedNode(obj),
                ) = (&q.graph_name, &q.subject, &q.object)
                && g.as_str() == DESIRED_GRAPH_IRI
                && obj.as_str() == require_entity_cls
            {
                Some(subj.as_str().to_string())
            } else {
                None
            }
        })
        .collect()
}

fn is_valid_realized_by_quad(q: &Quad, require_entities: &BTreeSet<String>) -> bool {
    let view = quad_to_view(q);
    is_valid_realized_by_binding(&view, require_entities)
}

fn resolve_git_commit(worktree_root: &Path, baseline: &str) -> Result<String, String> {
    let spec = format!("{baseline}^{{commit}}");
    let output = Command::new("git")
        .current_dir(worktree_root)
        .args(["rev-parse", "--verify", &spec])
        .output()
        .map_err(|err| format!("failed invoking git rev-parse: {err}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "unable to resolve baseline revision '{baseline}': {}",
            stderr.trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn list_baseline_governance_paths(
    worktree_root: &Path,
    commit_sha: &str,
) -> Result<BTreeSet<String>, VerifyError> {
    let mut cmd = Command::new("git");
    cmd.current_dir(worktree_root)
        .args(["ls-tree", "-r", "--name-only", commit_sha, "--"]);
    for f in PROTECTED_SINGLE_FILES {
        cmd.arg(f);
    }
    cmd.arg(PROTECTED_SHAPES_DIR);

    let output = cmd.output()?;
    if !output.status.success() {
        return Ok(BTreeSet::new());
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let paths = stdout
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| line.replace('\\', "/"))
        .collect();
    Ok(paths)
}

fn list_working_governance_paths(worktree_root: &Path) -> Result<BTreeSet<String>, VerifyError> {
    let mut paths = BTreeSet::new();
    for rel in PROTECTED_SINGLE_FILES {
        if worktree_root.join(rel).is_file() {
            paths.insert(rel.to_string());
        }
    }

    let shapes_dir = worktree_root.join(PROTECTED_SHAPES_DIR);
    if shapes_dir.is_dir() {
        collect_all_files_relative(worktree_root, &shapes_dir, &mut paths)?;
    }
    Ok(paths)
}

fn collect_all_files_relative(
    worktree_root: &Path,
    dir: &Path,
    out: &mut BTreeSet<String>,
) -> Result<(), std::io::Error> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            collect_all_files_relative(worktree_root, &path, out)?;
        } else if let Ok(rel) = path.strip_prefix(worktree_root) {
            out.insert(rel.to_string_lossy().replace('\\', "/"));
        }
    }
    Ok(())
}

fn read_git_blob(
    worktree_root: &Path,
    commit_sha: &str,
    rel_path: &str,
) -> Result<Vec<u8>, VerifyError> {
    let spec = format!("{commit_sha}:{rel_path}");
    let output = Command::new("git")
        .current_dir(worktree_root)
        .args(["show", &spec])
        .output()?;
    if !output.status.success() {
        return Err(VerifyError::Io(std::io::Error::other(format!(
            "git show {spec} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ))));
    }
    Ok(output.stdout)
}
