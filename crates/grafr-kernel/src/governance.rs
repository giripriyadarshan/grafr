//! Governance integrity, Change Plan delta validation, trust gating, and Three-Stage Oracle rules.

use std::collections::BTreeSet;

use crate::iri::is_concrete_code_entity_iri;
use crate::{DESIRED_GRAPH_IRI, REALIZED_BY_IRI};

/// Repository-relative path of the non-governance Change Plan staging artifact.
///
/// External coding/MCP agents may propose drafts here, and Stage 1 Governance treats this file
/// as non-governance staging without ever weakening `.grafr/desired.trig` delta protection.
pub const PLAN_DRAFT_REL_PATH: &str = ".grafr/plan-draft.trig";

/// Returns `true` ONLY for `.grafr/plan-draft.trig` (after backslash and optional leading `./`
/// normalization) so Stage 1 Governance never conflates `.grafr/plan-draft.trig` with
/// `.grafr/desired.trig` or other protected governance artifacts.
pub const fn is_non_governance_staging_path(rel_path: &str) -> bool {
    is_non_governance_staging_path_bytes(rel_path.as_bytes())
}

const fn is_non_governance_staging_path_bytes(bytes: &[u8]) -> bool {
    let target = PLAN_DRAFT_REL_PATH.as_bytes();
    let mut start = 0;
    while start + 1 < bytes.len()
        && bytes[start] == b'.'
        && (bytes[start + 1] == b'/' || bytes[start + 1] == b'\\')
    {
        start += 2;
    }
    if bytes.len() - start != target.len() {
        return false;
    }
    let mut i = 0;
    while i < target.len() {
        let b = bytes[start + i];
        let norm = if b == b'\\' { b'/' } else { b };
        if norm != target[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// Borrowed IRI projection of a single RDF quad for pure governance verification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuadRefView<'a> {
    pub graph_iri: Option<&'a str>,
    pub subject_iri: Option<&'a str>,
    pub predicate_iri: &'a str,
    pub object_iri: Option<&'a str>,
}

fn is_valid_realized_by_binding_with(
    quad: &QuadRefView<'_>,
    is_baseline_require_entity: impl Fn(&str) -> bool,
) -> bool {
    if quad.predicate_iri != REALIZED_BY_IRI || quad.graph_iri != Some(DESIRED_GRAPH_IRI) {
        return false;
    }
    let Some(subj) = quad.subject_iri else {
        return false;
    };
    if !is_baseline_require_entity(subj) {
        return false;
    }
    let Some(obj) = quad.object_iri else {
        return false;
    };
    is_concrete_code_entity_iri(obj) && obj != subj
}

/// Returns `true` iff `quad` is an authorized `gr:realizedBy` binding in `graph:desired` from a
/// baseline `gr:RequireEntity` subject to a distinct concrete `CodeEntity` IRI object.
pub fn is_valid_realized_by_binding(
    quad: &QuadRefView<'_>,
    baseline_require_entities: &BTreeSet<String>,
) -> bool {
    is_valid_realized_by_binding_with(quad, |subj| baseline_require_entities.contains(subj))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DesiredDeltaRejection {
    ProtectedRequirementsModified,
    UnauthorizedRealizedBy { index: usize },
    DuplicateRealizedBySubject { subject: String },
}

enum RawDeltaRejection<'a> {
    ProtectedRequirementsModified,
    UnauthorizedRealizedBy { index: usize },
    DuplicateRealizedBySubject { subject: &'a str },
}

fn verify_desired_plan_quads_delta_inner<'a, Q: PartialEq>(
    base_quads: &'a [(Q, QuadRefView<'a>)],
    work_quads: &'a [(Q, QuadRefView<'a>)],
    is_realized_by_pred: impl Fn(&str) -> bool,
    is_valid_binding: impl Fn(&QuadRefView<'_>) -> bool,
    find_duplicate_subject: impl FnOnce(&'a [(Q, QuadRefView<'a>)]) -> Option<&'a str>,
) -> Result<usize, RawDeltaRejection<'a>> {
    // Reject any newly introduced `gr:realizedBy` quad that failed the authorization check.
    for (idx, (q, view)) in work_quads.iter().enumerate() {
        if is_realized_by_pred(view.predicate_iri)
            && !is_valid_binding(view)
            && !base_quads
                .iter()
                .any(|(bq, bv)| !is_valid_binding(bv) && bq == q)
        {
            return Err(RawDeltaRejection::UnauthorizedRealizedBy { index: idx });
        }
    }

    // Protected quads must be sequence-identical between baseline and working tree.
    let mut bi = 0usize;
    let mut wi = 0usize;
    loop {
        while bi < base_quads.len() && is_valid_binding(&base_quads[bi].1) {
            bi += 1;
        }
        while wi < work_quads.len() && is_valid_binding(&work_quads[wi].1) {
            wi += 1;
        }
        match (bi < base_quads.len(), wi < work_quads.len()) {
            (false, false) => break,
            (true, true) if base_quads[bi].0 == work_quads[wi].0 => {
                bi += 1;
                wi += 1;
            }
            _ => return Err(RawDeltaRejection::ProtectedRequirementsModified),
        }
    }

    // Enforce single-valued functional cardinality on valid `gr:realizedBy` bindings.
    if let Some(subject) = find_duplicate_subject(work_quads) {
        return Err(RawDeltaRejection::DuplicateRealizedBySubject { subject });
    }

    // Count newly added valid `gr:realizedBy` bindings relative to baseline.
    let newly_added = work_quads
        .iter()
        .filter(|(wq, wv)| {
            is_valid_binding(wv)
                && !base_quads
                    .iter()
                    .any(|(bq, bv)| is_valid_binding(bv) && bq == wq)
        })
        .count();

    Ok(newly_added)
}

/// Verifies that working-tree `.grafr/desired.trig` quads modify only authorized, single-valued
/// `gr:realizedBy` bindings on baseline `gr:RequireEntity` operations, returning the number of
/// newly added valid bindings.
pub fn verify_desired_plan_quads_delta<Q: PartialEq>(
    base_quads: &[(Q, QuadRefView<'_>)],
    work_quads: &[(Q, QuadRefView<'_>)],
    baseline_require_entities: &BTreeSet<String>,
) -> Result<usize, DesiredDeltaRejection> {
    let is_valid = |view: &QuadRefView<'_>| {
        is_valid_realized_by_binding_with(view, |subj| baseline_require_entities.contains(subj))
    };
    verify_desired_plan_quads_delta_inner(
        base_quads,
        work_quads,
        |pred| pred == REALIZED_BY_IRI,
        is_valid,
        |work| {
            let mut seen_subjects: BTreeSet<&str> = BTreeSet::new();
            for (_, view) in work {
                if is_valid(view)
                    && let Some(subj) = view.subject_iri
                    && !seen_subjects.insert(subj)
                {
                    return Some(subj);
                }
            }
            None
        },
    )
    .map_err(|err| match err {
        RawDeltaRejection::ProtectedRequirementsModified => {
            DesiredDeltaRejection::ProtectedRequirementsModified
        }
        RawDeltaRejection::UnauthorizedRealizedBy { index } => {
            DesiredDeltaRejection::UnauthorizedRealizedBy { index }
        }
        RawDeltaRejection::DuplicateRealizedBySubject { subject } => {
            DesiredDeltaRejection::DuplicateRealizedBySubject {
                subject: subject.to_string(),
            }
        }
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustDecision {
    Untrusted,
    Trusted,
    ConfigChanged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BehavioralGateDecision {
    SkipGovernanceFailed,
    SkipNoCommands,
    DenyLedgerInsideWorktree,
    DenyUntrusted,
    DenyConfigChanged,
    Execute,
}

/// Evaluates whether the external human trust ledger matches the current verification digest.
pub fn evaluate_trust_decision(
    recorded_digest: Option<&str>,
    current_digest: &str,
) -> TrustDecision {
    match recorded_digest {
        None => TrustDecision::Untrusted,
        Some(recorded) if recorded == current_digest => TrustDecision::Trusted,
        Some(_) => TrustDecision::ConfigChanged,
    }
}

/// Decides whether Stage 3 Behavioral Gate commands may execute.
pub const fn evaluate_behavioral_gate_decision(
    governance_passed: bool,
    configured_commands: usize,
    ledger_outside_worktree: bool,
    trust: TrustDecision,
) -> BehavioralGateDecision {
    if !governance_passed {
        return BehavioralGateDecision::SkipGovernanceFailed;
    }
    if configured_commands == 0 {
        return BehavioralGateDecision::SkipNoCommands;
    }
    if !ledger_outside_worktree {
        return BehavioralGateDecision::DenyLedgerInsideWorktree;
    }
    match trust {
        TrustDecision::Untrusted => BehavioralGateDecision::DenyUntrusted,
        TrustDecision::ConfigChanged => BehavioralGateDecision::DenyConfigChanged,
        TrustDecision::Trusted => BehavioralGateDecision::Execute,
    }
}

/// Strict conjunction of all three verification oracle stages.
pub const fn evaluate_three_stage_verdict(
    governance_passed: bool,
    semantic_passed: bool,
    behavioral_passed: bool,
) -> bool {
    governance_passed && semantic_passed && behavioral_passed
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    const BASELINE_REQ: &str = "r1";
    const OTHER_REQ: &str = "r2";
    const VALID_ENTITY_1: &str = "urn:grafr:entity:a";
    const VALID_ENTITY_2: &str = "urn:grafr:entity:b";
    const BAD_ENTITY_EMPTY: &str = "urn:grafr:entity:";
    const BAD_ENTITY_WS: &str = "urn:grafr:entity:a b";
    const OTHER_GRAPH: &str = "g";
    const OTHER_PRED: &str = "p";

    fn is_baseline(subj: &str) -> bool {
        subj == BASELINE_REQ
    }

    fn any_quad_view() -> QuadRefView<'static> {
        let graph_tag: u8 = kani::any();
        kani::assume(graph_tag < 3);
        let graph_iri = match graph_tag {
            0 => None,
            1 => Some(DESIRED_GRAPH_IRI),
            _ => Some(OTHER_GRAPH),
        };

        let subj_tag: u8 = kani::any();
        kani::assume(subj_tag < 4);
        let subject_iri = match subj_tag {
            0 => None,
            1 => Some(BASELINE_REQ),
            2 => Some(OTHER_REQ),
            _ => Some(VALID_ENTITY_1),
        };

        let predicate_iri = if kani::any() {
            REALIZED_BY_IRI
        } else {
            OTHER_PRED
        };

        let obj_tag: u8 = kani::any();
        kani::assume(obj_tag < 6);
        let object_iri = match obj_tag {
            0 => None,
            1 => Some(VALID_ENTITY_1),
            2 => Some(VALID_ENTITY_2),
            3 => Some(BAD_ENTITY_EMPTY),
            4 => Some(BAD_ENTITY_WS),
            _ => Some(BASELINE_REQ),
        };

        QuadRefView {
            graph_iri,
            subject_iri,
            predicate_iri,
            object_iri,
        }
    }

    const DELTA_VALID_1: QuadRefView<'static> = QuadRefView {
        graph_iri: Some("g"),
        subject_iri: Some("1"),
        predicate_iri: "r",
        object_iri: Some("a"),
    };
    const DELTA_VALID_2: QuadRefView<'static> = QuadRefView {
        graph_iri: Some("g"),
        subject_iri: Some("1"),
        predicate_iri: "r",
        object_iri: Some("b"),
    };
    const DELTA_UNAUTH: QuadRefView<'static> = QuadRefView {
        graph_iri: Some("g"),
        subject_iri: Some("2"),
        predicate_iri: "r",
        object_iri: Some("a"),
    };
    const DELTA_PROTECTED: QuadRefView<'static> = QuadRefView {
        graph_iri: Some("g"),
        subject_iri: Some("1"),
        predicate_iri: "p",
        object_iri: Some("1"),
    };

    fn any_delta_quad_view() -> (u8, QuadRefView<'static>) {
        let tag: u8 = kani::any();
        kani::assume(tag < 4);
        let view = match tag {
            0 => DELTA_VALID_1,
            1 => DELTA_VALID_2,
            2 => DELTA_UNAUTH,
            _ => DELTA_PROTECTED,
        };
        (tag, view)
    }

    #[kani::proof]
    #[kani::unwind(44)]
    fn verify_realized_by_binding_rejects_invalid_graph_subject_object_or_self() {
        let view = any_quad_view();
        let allowed = is_valid_realized_by_binding_with(&view, is_baseline);

        if view.predicate_iri != REALIZED_BY_IRI {
            assert!(!allowed);
        }
        if view.graph_iri != Some(DESIRED_GRAPH_IRI) {
            assert!(!allowed);
        }
        if view.subject_iri != Some(BASELINE_REQ) {
            assert!(!allowed);
        }
        if !matches!(view.object_iri, Some(VALID_ENTITY_1) | Some(VALID_ENTITY_2)) {
            assert!(!allowed);
        }
        if view.subject_iri == view.object_iri {
            assert!(!allowed);
        }
        if allowed {
            assert_eq!(view.predicate_iri, REALIZED_BY_IRI);
            assert_eq!(view.graph_iri, Some(DESIRED_GRAPH_IRI));
            assert_eq!(view.subject_iri, Some(BASELINE_REQ));
            assert!(
                view.object_iri == Some(VALID_ENTITY_1) || view.object_iri == Some(VALID_ENTITY_2)
            );
        }
    }

    #[kani::proof]
    #[kani::unwind(4)]
    fn verify_desired_delta_exact_parity_with_protected_projection_and_cardinality() {
        let b0 = any_delta_quad_view();
        let b1 = any_delta_quad_view();
        let w0 = any_delta_quad_view();
        let w1 = any_delta_quad_view();

        let b_len: usize = kani::any();
        let w_len: usize = kani::any();
        kani::assume(b_len <= 2 && w_len <= 2);

        let base_arr = [b0, b1];
        let work_arr = [w0, w1];
        let base_slice = &base_arr[..b_len];
        let work_slice = &work_arr[..w_len];

        let is_rb = |p: &str| p.len() == 1 && p.as_bytes()[0] == b'r';
        let is_valid = |v: &QuadRefView<'_>| {
            is_rb(v.predicate_iri)
                && matches!(v.subject_iri, Some(s) if s.len() == 1 && s.as_bytes()[0] == b'1')
        };

        let res = verify_desired_plan_quads_delta_inner(
            base_slice,
            work_slice,
            is_rb,
            is_valid,
            |work| {
                for i in 0..work.len() {
                    if is_valid(&work[i].1)
                        && let Some(si) = work[i].1.subject_iri
                    {
                        let sb_i = si.as_bytes()[0];
                        for j in (i + 1)..work.len() {
                            if is_valid(&work[j].1)
                                && let Some(sj) = work[j].1.subject_iri
                                && sj.as_bytes()[0] == sb_i
                            {
                                return Some(si);
                            }
                        }
                    }
                }
                None
            },
        );

        let mut base_prot_count = 0usize;
        for (_, v) in base_slice {
            if !is_valid(v) {
                base_prot_count += 1;
            }
        }
        let mut work_prot_count = 0usize;
        for (_, v) in work_slice {
            if !is_valid(v) {
                work_prot_count += 1;
            }
        }
        let mut work_valid_count = 0usize;
        for (_, v) in work_slice {
            if is_valid(v) {
                work_valid_count += 1;
            }
        }

        match res {
            Ok(added) => {
                // Protected cardinality preserved and no duplicate valid realizedBy subjects.
                assert_eq!(base_prot_count, work_prot_count);
                assert!(work_valid_count <= 1);
                assert!(added <= work_valid_count);
            }
            Err(RawDeltaRejection::UnauthorizedRealizedBy { index }) => {
                assert!(index < w_len);
                assert!(is_rb(work_slice[index].1.predicate_iri));
                assert!(!is_valid(&work_slice[index].1));
            }
            Err(RawDeltaRejection::DuplicateRealizedBySubject { subject }) => {
                assert_eq!(subject.as_bytes()[0], b'1');
                assert!(work_valid_count >= 2);
            }
            Err(RawDeltaRejection::ProtectedRequirementsModified) => {}
        }
    }

    #[kani::proof]
    #[kani::unwind(5)]
    fn verify_behavioral_gate_never_executes_untrusted_or_inside_repo_or_after_gov_fail() {
        let governance_passed: bool = kani::any();
        let configured_commands: usize = kani::any();
        let ledger_outside_worktree: bool = kani::any();
        let trust_tag: u8 = kani::any();
        kani::assume(trust_tag < 3);
        let trust = match trust_tag {
            0 => TrustDecision::Untrusted,
            1 => TrustDecision::Trusted,
            _ => TrustDecision::ConfigChanged,
        };

        let decision = evaluate_behavioral_gate_decision(
            governance_passed,
            configured_commands,
            ledger_outside_worktree,
            trust,
        );
        let executes = decision == BehavioralGateDecision::Execute;
        assert_eq!(
            executes,
            governance_passed
                && configured_commands > 0
                && ledger_outside_worktree
                && trust == TrustDecision::Trusted
        );

        let rec_tag: u8 = kani::any();
        kani::assume(rec_tag < 3);
        let recorded = match rec_tag {
            0 => None,
            1 => Some("abc"),
            _ => Some("def"),
        };
        let current = if kani::any() { "abc" } else { "def" };
        let trust_eval = evaluate_trust_decision(recorded, current);
        match recorded {
            None => assert_eq!(trust_eval, TrustDecision::Untrusted),
            Some(r) if r == current => assert_eq!(trust_eval, TrustDecision::Trusted),
            Some(_) => assert_eq!(trust_eval, TrustDecision::ConfigChanged),
        }
    }

    #[kani::proof]
    fn verify_three_stage_oracle_is_strict_conjunction() {
        let gov: bool = kani::any();
        let sem: bool = kani::any();
        let beh: bool = kani::any();

        let verdict = evaluate_three_stage_verdict(gov, sem, beh);
        assert_eq!(verdict, gov && sem && beh);
        if !gov || !sem || !beh {
            assert!(!verdict);
        }
    }

    #[kani::proof]
    #[kani::unwind(28)]
    fn verify_non_governance_staging_path_never_matches_governance_artifacts() {
        assert!(is_non_governance_staging_path(PLAN_DRAFT_REL_PATH));
        assert!(is_non_governance_staging_path(".grafr\\plan-draft.trig"));
        assert!(is_non_governance_staging_path("./.grafr/plan-draft.trig"));

        assert!(!is_non_governance_staging_path(".grafr/desired.trig"));
        assert!(!is_non_governance_staging_path(".grafr/ontology.ttl"));
        assert!(!is_non_governance_staging_path(".grafr/config.toml"));
        assert!(!is_non_governance_staging_path(
            ".grafr/shapes/architecture.shacl.ttl"
        ));
        assert!(!is_non_governance_staging_path(
            "sub/.grafr/plan-draft.trig"
        ));
        assert!(!is_non_governance_staging_path(
            ".grafr/../.grafr/desired.trig"
        ));

        let prefix = b".grafr/";
        let suffix_len: usize = kani::any();
        kani::assume(suffix_len <= 16);
        let suffix: [u8; 16] = kani::any();
        let mut buf = [0u8; 23];
        let mut i = 0;
        while i < prefix.len() {
            buf[i] = prefix[i];
            i += 1;
        }
        let mut j = 0;
        while j < suffix_len {
            buf[prefix.len() + j] = suffix[j];
            j += 1;
        }
        // Any `.grafr/<suffix>` with suffix_len <= 16 cannot match `plan-draft.trig` (len 15)
        // unless suffix_len == 15 and the bytes match `plan-draft.trig`.
        if is_non_governance_staging_path_bytes(&buf[..prefix.len() + suffix_len]) {
            assert_eq!(suffix_len, 15);
            assert_eq!(buf[prefix.len()], b'p');
            assert_eq!(buf[prefix.len() + 14], b'g');
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req_set() -> BTreeSet<String> {
        BTreeSet::from(["urn:grafr:plan:require-entity:refund".to_string()])
    }

    #[test]
    fn desired_delta_allows_single_valid_realized_by_and_rejects_violations() {
        let reqs = req_set();
        let req_quad = (
            "req_type",
            QuadRefView {
                graph_iri: Some(DESIRED_GRAPH_IRI),
                subject_iri: Some("urn:grafr:plan:require-entity:refund"),
                predicate_iri: "http://www.w3.org/1999/02/22-rdf-syntax-ns#type",
                object_iri: Some("https://grafr.dev/ontology/core#RequireEntity"),
            },
        );
        let realized_1 = (
            "realized_1",
            QuadRefView {
                graph_iri: Some(DESIRED_GRAPH_IRI),
                subject_iri: Some("urn:grafr:plan:require-entity:refund"),
                predicate_iri: REALIZED_BY_IRI,
                object_iri: Some("urn:grafr:entity:src/refund.rs#RefundService"),
            },
        );
        let realized_2 = (
            "realized_2",
            QuadRefView {
                graph_iri: Some(DESIRED_GRAPH_IRI),
                subject_iri: Some("urn:grafr:plan:require-entity:refund"),
                predicate_iri: REALIZED_BY_IRI,
                object_iri: Some("urn:grafr:entity:src/refund.rs#OtherService"),
            },
        );
        let unauthorized = (
            "unauth",
            QuadRefView {
                graph_iri: Some(DESIRED_GRAPH_IRI),
                subject_iri: Some("urn:grafr:plan:forbid-relation:legacy"),
                predicate_iri: REALIZED_BY_IRI,
                object_iri: Some("urn:grafr:entity:src/refund.rs#RefundService"),
            },
        );

        assert!(is_valid_realized_by_binding(&realized_1.1, &reqs));
        assert!(!is_valid_realized_by_binding(&unauthorized.1, &reqs));

        assert_eq!(
            verify_desired_plan_quads_delta(&[req_quad], &[req_quad, realized_1], &reqs),
            Ok(1)
        );
        assert_eq!(
            verify_desired_plan_quads_delta(
                &[req_quad],
                &[req_quad, realized_1, realized_2],
                &reqs
            ),
            Err(DesiredDeltaRejection::DuplicateRealizedBySubject {
                subject: "urn:grafr:plan:require-entity:refund".to_string()
            })
        );
        assert_eq!(
            verify_desired_plan_quads_delta(&[req_quad], &[req_quad, unauthorized], &reqs),
            Err(DesiredDeltaRejection::UnauthorizedRealizedBy { index: 1 })
        );
        assert_eq!(
            verify_desired_plan_quads_delta(&[req_quad], &[], &reqs),
            Err(DesiredDeltaRejection::ProtectedRequirementsModified)
        );
    }

    #[test]
    fn trust_behavioral_gate_and_oracle_behave_strictly() {
        assert_eq!(
            evaluate_trust_decision(None, "aaa"),
            TrustDecision::Untrusted
        );
        assert_eq!(
            evaluate_trust_decision(Some("aaa"), "aaa"),
            TrustDecision::Trusted
        );
        assert_eq!(
            evaluate_trust_decision(Some("aaa"), "bbb"),
            TrustDecision::ConfigChanged
        );
        assert_eq!(
            evaluate_behavioral_gate_decision(false, 2, true, TrustDecision::Trusted),
            BehavioralGateDecision::SkipGovernanceFailed
        );
        assert_eq!(
            evaluate_behavioral_gate_decision(true, 0, true, TrustDecision::Untrusted),
            BehavioralGateDecision::SkipNoCommands
        );
        assert_eq!(
            evaluate_behavioral_gate_decision(true, 1, false, TrustDecision::Trusted),
            BehavioralGateDecision::DenyLedgerInsideWorktree
        );
        assert_eq!(
            evaluate_behavioral_gate_decision(true, 1, true, TrustDecision::Untrusted),
            BehavioralGateDecision::DenyUntrusted
        );
        assert_eq!(
            evaluate_behavioral_gate_decision(true, 1, true, TrustDecision::ConfigChanged),
            BehavioralGateDecision::DenyConfigChanged
        );
        assert_eq!(
            evaluate_behavioral_gate_decision(true, 1, true, TrustDecision::Trusted),
            BehavioralGateDecision::Execute
        );
        assert!(evaluate_three_stage_verdict(true, true, true));
        assert!(!evaluate_three_stage_verdict(true, false, true));
    }

    #[test]
    fn non_governance_staging_path_is_strictly_plan_draft() {
        assert!(is_non_governance_staging_path(PLAN_DRAFT_REL_PATH));
        assert!(is_non_governance_staging_path(".grafr\\plan-draft.trig"));
        assert!(is_non_governance_staging_path("./.grafr/plan-draft.trig"));
        assert!(!is_non_governance_staging_path(".grafr/desired.trig"));
        assert!(!is_non_governance_staging_path(".grafr/ontology.ttl"));
        assert!(!is_non_governance_staging_path(".grafr/config.toml"));
        assert!(!is_non_governance_staging_path(
            ".grafr/shapes/architecture.shacl.ttl"
        ));
        assert!(!is_non_governance_staging_path(
            "nested/.grafr/plan-draft.trig"
        ));
        assert!(!is_non_governance_staging_path(
            ".grafr/plan-draft.trig.bak"
        ));
    }
}
