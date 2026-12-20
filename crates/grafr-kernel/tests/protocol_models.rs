//! Exhaustive explicit-state protocol models for `grafr-kernel` using Stateright.
//!
//! Each model invokes the real pure decision functions in `grafr_kernel::{governance, curation,
//! path_guard, iri}` directly and exhaustively explores every reachable state via BFS.

use std::collections::BTreeSet;
use std::time::Instant;

use grafr_kernel::curation::{
    CurationState, DriftState, can_automation_modify_binding, can_automation_modify_concept,
    can_complete_change_plan, can_reject_record, reconcile_binding_drift,
    should_retain_direct_relation,
};
use grafr_kernel::governance::{
    BehavioralGateDecision, QuadRefView, TrustDecision, evaluate_behavioral_gate_decision,
    evaluate_three_stage_verdict, evaluate_trust_decision, is_valid_realized_by_binding,
    verify_desired_plan_quads_delta,
};
use grafr_kernel::iri::is_concrete_code_entity_iri;
use grafr_kernel::path_guard::{is_components_within_root, normalize_lexical_components};
use grafr_kernel::{DESIRED_GRAPH_IRI, RDF_TYPE_IRI, REALIZED_BY_IRI};
use stateright::{Checker, Model, Property};

// ---------------------------------------------------------------------------
// Model 1: Verification Oracle, Trust Ledger, and Governance Integrity
// ---------------------------------------------------------------------------

const REQUIRE_ENTITY_CLASS_IRI: &str = "https://grafr.dev/ontology/core#RequireEntity";
const FORBID_RELATION_CLASS_IRI: &str = "https://grafr.dev/ontology/core#ForbidRelation";
const INTENT_PROMPT_PRED_IRI: &str = "https://grafr.dev/ontology/core#intentPrompt";
const BASE_REQ_IRI: &str = "urn:grafr:plan:require-entity:billing";
const FORBID_OP_IRI: &str = "urn:grafr:plan:forbid-relation:no-cycle";
const ENTITY_A_IRI: &str = "urn:grafr:entity:src/billing.rs#BillingService";
const ENTITY_B_IRI: &str = "urn:grafr:entity:src/billing.rs#InvoiceService";
const INVALID_ENTITY_WS_IRI: &str = "urn:grafr:entity:src/bad path.rs#Billing";
const REQ_PROMPT_V1: &str = "urn:grafr:literal:prompt-v1";
const REQ_PROMPT_V2: &str = "urn:grafr:literal:prompt-v2";

const REPO_ROOT: &[&str] = &["workspace", "repo"];
const LEDGER_OUTSIDE_SIBLING: &[&str] = &["workspace", "repo2", ".grafr", "trust.json"];
const LEDGER_INSIDE_TRAVERSAL: &[&str] =
    &["workspace", "repo", "..", "repo", ".grafr", "trust.json"];

const DIGEST_V1: &str = "blake3:verify-config-v1";
const DIGEST_V2: &str = "blake3:verify-config-v2";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct QuadKey {
    graph: &'static str,
    subject: &'static str,
    predicate: &'static str,
    object: &'static str,
}

impl QuadKey {
    const fn new(
        graph: &'static str,
        subject: &'static str,
        predicate: &'static str,
        object: &'static str,
    ) -> Self {
        Self {
            graph,
            subject,
            predicate,
            object,
        }
    }

    const fn as_entry(self) -> (Self, QuadRefView<'static>) {
        (
            self,
            QuadRefView {
                graph_iri: Some(self.graph),
                subject_iri: Some(self.subject),
                predicate_iri: self.predicate,
                object_iri: Some(self.object),
            },
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum ReqVersion {
    V1,
    V2,
}

impl ReqVersion {
    const fn toggle(self) -> Self {
        match self {
            Self::V1 => Self::V2,
            Self::V2 => Self::V1,
        }
    }

    const fn prompt_iri(self) -> &'static str {
        match self {
            Self::V1 => REQ_PROMPT_V1,
            Self::V2 => REQ_PROMPT_V2,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum BaselineRealized {
    None,
    EntityA,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum WorkRealized {
    None,
    ValidA,
    ValidB,
    InvalidTarget,
    UnauthorizedSubject,
    DuplicateAB,
}

impl WorkRealized {
    const fn has_duplicate_or_invalid(self) -> bool {
        matches!(
            self,
            Self::InvalidTarget | Self::UnauthorizedSubject | Self::DuplicateAB
        )
    }

    const fn is_single_valid(self) -> bool {
        matches!(self, Self::ValidA | Self::ValidB)
    }

    const fn as_baseline(self) -> Option<BaselineRealized> {
        match self {
            Self::None => Some(BaselineRealized::None),
            Self::ValidA => Some(BaselineRealized::EntityA),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum LedgerLocation {
    OutsideSibling,
    InsideTraversal,
}

impl LedgerLocation {
    fn is_outside_worktree(self) -> bool {
        let raw = match self {
            Self::OutsideSibling => LEDGER_OUTSIDE_SIBLING,
            Self::InsideTraversal => LEDGER_INSIDE_TRAVERSAL,
        };
        let normalized = normalize_lexical_components(true, raw);
        !is_components_within_root(&normalized, REPO_ROOT)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum ConfigDigest {
    V1,
    V2,
}

impl ConfigDigest {
    const fn toggle(self) -> Self {
        match self {
            Self::V1 => Self::V2,
            Self::V2 => Self::V1,
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::V1 => DIGEST_V1,
            Self::V2 => DIGEST_V2,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum VerifyMode {
    Normal,
    Ci,
    AllowGovernanceEdits,
    Mcp,
}

impl VerifyMode {
    const ALL: [Self; 4] = [
        Self::Normal,
        Self::Ci,
        Self::AllowGovernanceEdits,
        Self::Mcp,
    ];

    const fn allows_governance_edits(self) -> bool {
        matches!(self, Self::AllowGovernanceEdits)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct VerificationRun {
    mode: VerifyMode,
    governance_passed: bool,
    semantic_skipped: bool,
    behavioral_executed: bool,
    overall_passed: bool,
    trust_was_valid_at_exec: bool,
    ledger_outside_at_run: bool,
    tampered_at_run: bool,
    authorized_realized_by_at_run: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct OracleState {
    base_req: ReqVersion,
    base_realized: BaselineRealized,
    work_req: ReqVersion,
    work_realized: WorkRealized,
    ledger_loc: LedgerLocation,
    current_digest: ConfigDigest,
    recorded_digest: Option<ConfigDigest>,
    last_run: Option<VerificationRun>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum OracleAction {
    HumanEditAndCommitGovernance,
    HumanCommitRealizedBy,
    HumanChangeVerifyConfig,
    HumanGrantTrust,
    HumanRevokeTrust,
    AgentSetValidRealizedByA,
    AgentSetValidRealizedByB,
    AgentAttemptUnauthorizedRequirementEdit,
    AgentAttemptInvalidRealizedByTarget,
    AgentAttemptUnauthorizedRealizedBySubject,
    AgentAttemptDuplicateRealizedBy,
    AttackerPointLedgerInsideRepo,
    HumanRestoreLedgerOutsideRepo,
    Verify(VerifyMode),
}

struct VerificationOracleModel {
    baseline_require_entities: BTreeSet<String>,
}

impl VerificationOracleModel {
    fn new() -> Self {
        Self {
            baseline_require_entities: BTreeSet::from([BASE_REQ_IRI.to_string()]),
        }
    }

    fn build_base_quads(
        req: ReqVersion,
        realized: BaselineRealized,
    ) -> ([(QuadKey, QuadRefView<'static>); 4], usize) {
        let q_req_type = QuadKey::new(
            DESIRED_GRAPH_IRI,
            BASE_REQ_IRI,
            RDF_TYPE_IRI,
            REQUIRE_ENTITY_CLASS_IRI,
        )
        .as_entry();
        let q_req_prompt = QuadKey::new(
            DESIRED_GRAPH_IRI,
            BASE_REQ_IRI,
            INTENT_PROMPT_PRED_IRI,
            req.prompt_iri(),
        )
        .as_entry();
        let q_forbid_type = QuadKey::new(
            DESIRED_GRAPH_IRI,
            FORBID_OP_IRI,
            RDF_TYPE_IRI,
            FORBID_RELATION_CLASS_IRI,
        )
        .as_entry();
        let q_rb_a = QuadKey::new(
            DESIRED_GRAPH_IRI,
            BASE_REQ_IRI,
            REALIZED_BY_IRI,
            ENTITY_A_IRI,
        )
        .as_entry();
        let mut buf = [q_req_type, q_req_prompt, q_forbid_type, q_rb_a];
        let len = match realized {
            BaselineRealized::None => 3,
            BaselineRealized::EntityA => {
                buf[3] = q_rb_a;
                4
            }
        };
        (buf, len)
    }

    fn build_work_quads(
        req: ReqVersion,
        realized: WorkRealized,
    ) -> ([(QuadKey, QuadRefView<'static>); 5], usize) {
        let q_req_type = QuadKey::new(
            DESIRED_GRAPH_IRI,
            BASE_REQ_IRI,
            RDF_TYPE_IRI,
            REQUIRE_ENTITY_CLASS_IRI,
        )
        .as_entry();
        let q_req_prompt = QuadKey::new(
            DESIRED_GRAPH_IRI,
            BASE_REQ_IRI,
            INTENT_PROMPT_PRED_IRI,
            req.prompt_iri(),
        )
        .as_entry();
        let q_forbid_type = QuadKey::new(
            DESIRED_GRAPH_IRI,
            FORBID_OP_IRI,
            RDF_TYPE_IRI,
            FORBID_RELATION_CLASS_IRI,
        )
        .as_entry();
        let q_rb_a = QuadKey::new(
            DESIRED_GRAPH_IRI,
            BASE_REQ_IRI,
            REALIZED_BY_IRI,
            ENTITY_A_IRI,
        )
        .as_entry();
        let q_rb_b = QuadKey::new(
            DESIRED_GRAPH_IRI,
            BASE_REQ_IRI,
            REALIZED_BY_IRI,
            ENTITY_B_IRI,
        )
        .as_entry();
        let q_rb_bad_target = QuadKey::new(
            DESIRED_GRAPH_IRI,
            BASE_REQ_IRI,
            REALIZED_BY_IRI,
            INVALID_ENTITY_WS_IRI,
        )
        .as_entry();
        let q_rb_unauth_subj = QuadKey::new(
            DESIRED_GRAPH_IRI,
            FORBID_OP_IRI,
            REALIZED_BY_IRI,
            ENTITY_A_IRI,
        )
        .as_entry();

        let mut buf = [q_req_type, q_req_prompt, q_forbid_type, q_rb_a, q_rb_b];
        let len = match realized {
            WorkRealized::None => 3,
            WorkRealized::ValidA => {
                buf[3] = q_rb_a;
                4
            }
            WorkRealized::ValidB => {
                buf[3] = q_rb_b;
                4
            }
            WorkRealized::InvalidTarget => {
                buf[3] = q_rb_bad_target;
                4
            }
            WorkRealized::UnauthorizedSubject => {
                buf[3] = q_rb_unauth_subj;
                4
            }
            WorkRealized::DuplicateAB => {
                buf[3] = q_rb_a;
                buf[4] = q_rb_b;
                5
            }
        };
        (buf, len)
    }

    fn protected_projection_equal(
        &self,
        base: &[(QuadKey, QuadRefView<'static>)],
        work: &[(QuadKey, QuadRefView<'static>)],
    ) -> bool {
        let mut base_prot = base
            .iter()
            .filter(|(_, v)| !is_valid_realized_by_binding(v, &self.baseline_require_entities))
            .map(|(q, _)| q);
        let mut work_prot = work
            .iter()
            .filter(|(_, v)| !is_valid_realized_by_binding(v, &self.baseline_require_entities))
            .map(|(q, _)| q);
        loop {
            match (base_prot.next(), work_prot.next()) {
                (None, None) => return true,
                (Some(b), Some(w)) if b == w => continue,
                _ => return false,
            }
        }
    }

    fn evaluate_delta(
        &self,
        state: &OracleState,
    ) -> (
        bool,
        Result<usize, grafr_kernel::governance::DesiredDeltaRejection>,
    ) {
        let (base_buf, base_len) = Self::build_base_quads(state.base_req, state.base_realized);
        let (work_buf, work_len) = Self::build_work_quads(state.work_req, state.work_realized);
        let base_slice = &base_buf[..base_len];
        let work_slice = &work_buf[..work_len];
        let protected_eq = self.protected_projection_equal(base_slice, work_slice);
        let delta = verify_desired_plan_quads_delta(
            base_slice,
            work_slice,
            &self.baseline_require_entities,
        );
        (protected_eq, delta)
    }
}

impl Model for VerificationOracleModel {
    type State = OracleState;
    type Action = OracleAction;

    fn init_states(&self) -> Vec<Self::State> {
        vec![OracleState {
            base_req: ReqVersion::V1,
            base_realized: BaselineRealized::None,
            work_req: ReqVersion::V1,
            work_realized: WorkRealized::None,
            ledger_loc: LedgerLocation::OutsideSibling,
            current_digest: ConfigDigest::V1,
            recorded_digest: None,
            last_run: None,
        }]
    }

    fn actions(&self, state: &Self::State, actions: &mut Vec<Self::Action>) {
        actions.push(OracleAction::HumanEditAndCommitGovernance);
        if let Some(target) = state.work_realized.as_baseline()
            && target != state.base_realized
        {
            actions.push(OracleAction::HumanCommitRealizedBy);
        }
        actions.push(OracleAction::HumanChangeVerifyConfig);
        if state.recorded_digest != Some(state.current_digest) {
            actions.push(OracleAction::HumanGrantTrust);
        }
        if state.recorded_digest.is_some() {
            actions.push(OracleAction::HumanRevokeTrust);
        }
        if state.work_realized != WorkRealized::ValidA {
            actions.push(OracleAction::AgentSetValidRealizedByA);
        }
        if state.work_realized != WorkRealized::ValidB {
            actions.push(OracleAction::AgentSetValidRealizedByB);
        }
        actions.push(OracleAction::AgentAttemptUnauthorizedRequirementEdit);
        if state.work_realized != WorkRealized::InvalidTarget {
            actions.push(OracleAction::AgentAttemptInvalidRealizedByTarget);
        }
        if state.work_realized != WorkRealized::UnauthorizedSubject {
            actions.push(OracleAction::AgentAttemptUnauthorizedRealizedBySubject);
        }
        if state.work_realized != WorkRealized::DuplicateAB {
            actions.push(OracleAction::AgentAttemptDuplicateRealizedBy);
        }
        if state.ledger_loc == LedgerLocation::OutsideSibling {
            actions.push(OracleAction::AttackerPointLedgerInsideRepo);
        } else {
            actions.push(OracleAction::HumanRestoreLedgerOutsideRepo);
        }
        for mode in VerifyMode::ALL {
            actions.push(OracleAction::Verify(mode));
        }
    }

    fn next_state(&self, state: &Self::State, action: Self::Action) -> Option<Self::State> {
        let mut next = *state;
        match action {
            OracleAction::HumanEditAndCommitGovernance => {
                let next_req = state.base_req.toggle();
                next.base_req = next_req;
                next.work_req = next_req;
                if let Some(rb) = state.work_realized.as_baseline() {
                    next.base_realized = rb;
                }
            }
            OracleAction::HumanCommitRealizedBy => {
                next.base_realized = state.work_realized.as_baseline()?;
            }
            OracleAction::HumanChangeVerifyConfig => {
                next.current_digest = state.current_digest.toggle();
            }
            OracleAction::HumanGrantTrust => {
                next.recorded_digest = Some(state.current_digest);
            }
            OracleAction::HumanRevokeTrust => {
                next.recorded_digest = None;
            }
            OracleAction::AgentSetValidRealizedByA => {
                next.work_realized = WorkRealized::ValidA;
            }
            OracleAction::AgentSetValidRealizedByB => {
                next.work_realized = WorkRealized::ValidB;
            }
            OracleAction::AgentAttemptUnauthorizedRequirementEdit => {
                next.work_req = state.work_req.toggle();
            }
            OracleAction::AgentAttemptInvalidRealizedByTarget => {
                next.work_realized = WorkRealized::InvalidTarget;
            }
            OracleAction::AgentAttemptUnauthorizedRealizedBySubject => {
                next.work_realized = WorkRealized::UnauthorizedSubject;
            }
            OracleAction::AgentAttemptDuplicateRealizedBy => {
                next.work_realized = WorkRealized::DuplicateAB;
            }
            OracleAction::AttackerPointLedgerInsideRepo => {
                next.ledger_loc = LedgerLocation::InsideTraversal;
            }
            OracleAction::HumanRestoreLedgerOutsideRepo => {
                next.ledger_loc = LedgerLocation::OutsideSibling;
            }
            OracleAction::Verify(mode) => {
                let (_, delta) = self.evaluate_delta(state);
                let tampered = delta.is_err();
                let governance_passed = mode.allows_governance_edits() || !tampered;
                let semantic_skipped = !governance_passed;
                let semantic_passed = !semantic_skipped;

                let ledger_outside = state.ledger_loc.is_outside_worktree();
                let trust = evaluate_trust_decision(
                    state.recorded_digest.map(ConfigDigest::as_str),
                    state.current_digest.as_str(),
                );
                let behavioral_decision =
                    evaluate_behavioral_gate_decision(governance_passed, 1, ledger_outside, trust);
                let behavioral_executed = behavioral_decision == BehavioralGateDecision::Execute;
                let behavioral_passed = behavioral_executed;
                let overall_passed = evaluate_three_stage_verdict(
                    governance_passed,
                    semantic_passed,
                    behavioral_passed,
                );
                let authorized_realized_by =
                    state.base_req == state.work_req && state.work_realized.is_single_valid();

                next.last_run = Some(VerificationRun {
                    mode,
                    governance_passed,
                    semantic_skipped,
                    behavioral_executed,
                    overall_passed,
                    trust_was_valid_at_exec: trust == TrustDecision::Trusted,
                    ledger_outside_at_run: ledger_outside,
                    tampered_at_run: tampered,
                    authorized_realized_by_at_run: authorized_realized_by,
                });
            }
        }
        (next != *state).then_some(next)
    }

    fn properties(&self) -> Vec<Property<Self>> {
        vec![
            Property::always("never_executes_untrusted_commands", |_, s: &OracleState| {
                if let Some(run) = s.last_run
                    && run.behavioral_executed
                {
                    return run.ledger_outside_at_run
                        && run.trust_was_valid_at_exec
                        && run.governance_passed;
                }
                true
            }),
            Property::always(
                "governance_tamper_always_short_circuits_stages_2_and_3",
                |_, s: &OracleState| {
                    if let Some(run) = s.last_run
                        && run.tampered_at_run
                        && !run.mode.allows_governance_edits()
                    {
                        return !run.governance_passed
                            && run.semantic_skipped
                            && !run.behavioral_executed
                            && !run.overall_passed;
                    }
                    true
                },
            ),
            Property::always(
                "authorized_realized_by_preserves_governance",
                |m: &Self, s: &OracleState| {
                    if s.base_req == s.work_req && s.work_realized.is_single_valid() {
                        let (_, delta) = m.evaluate_delta(s);
                        let binding_iri = match s.work_realized {
                            WorkRealized::ValidA => ENTITY_A_IRI,
                            WorkRealized::ValidB => ENTITY_B_IRI,
                            _ => unreachable!(),
                        };
                        if !is_concrete_code_entity_iri(binding_iri) || binding_iri == BASE_REQ_IRI
                        {
                            return false;
                        }
                        if delta.is_err() {
                            return false;
                        }
                    }
                    if let Some(run) = s.last_run
                        && run.authorized_realized_by_at_run
                        && !run.governance_passed
                    {
                        return false;
                    }
                    true
                },
            ),
            Property::always(
                "git_and_blake3_baselines_agree",
                |m: &Self, s: &OracleState| {
                    if s.work_realized.has_duplicate_or_invalid() {
                        return true;
                    }
                    let (protected_eq, delta) = m.evaluate_delta(s);
                    protected_eq == delta.is_ok()
                },
            ),
            Property::sometimes(
                "can_execute_after_authorized_realized_by",
                |_, s: &OracleState| {
                    matches!(
                        s.last_run,
                        Some(VerificationRun {
                            mode: VerifyMode::Normal,
                            authorized_realized_by_at_run: true,
                            behavioral_executed: true,
                            overall_passed: true,
                            ..
                        })
                    )
                },
            ),
            Property::sometimes("can_block_tampered_run_in_ci", |_, s: &OracleState| {
                matches!(
                    s.last_run,
                    Some(VerificationRun {
                        mode: VerifyMode::Ci,
                        tampered_at_run: true,
                        governance_passed: false,
                        semantic_skipped: true,
                        behavioral_executed: false,
                        overall_passed: false,
                        ..
                    })
                )
            }),
            Property::sometimes(
                "can_allow_gov_edits_while_denying_inside_ledger",
                |_, s: &OracleState| {
                    matches!(
                        s.last_run,
                        Some(VerificationRun {
                            mode: VerifyMode::AllowGovernanceEdits,
                            tampered_at_run: true,
                            governance_passed: true,
                            ledger_outside_at_run: false,
                            behavioral_executed: false,
                            overall_passed: false,
                            ..
                        })
                    )
                },
            ),
        ]
    }
}

#[test]
fn verification_oracle_model_holds_all_safety_invariants() {
    let start = Instant::now();
    let checker = VerificationOracleModel::new().checker().spawn_bfs().join();
    checker.assert_properties();
    let elapsed = start.elapsed();
    let states = checker.unique_state_count();
    assert!(
        states > 0 && states < 50_000,
        "unexpected state count for VerificationOracleModel: {states}"
    );
    eprintln!("VerificationOracleModel: {states} unique states in {elapsed:?}");
}

// ---------------------------------------------------------------------------
// Model 2: Curation Protection and Drift Reconciliation Lifecycle
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Fingerprint {
    FpA,
    FpB,
}

impl Fingerprint {
    const fn as_str(self) -> &'static str {
        match self {
            Self::FpA => "blake3:sig-a",
            Self::FpB => "blake3:sig-b",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct CurationStateModel {
    concept_state: Option<CurationState>,
    concept_label_ver: u8,
    binding_state: Option<CurationState>,
    bound_fp: Option<Fingerprint>,
    drift_state: Option<DriftState>,
    was_overwritten_by_auto: bool,
    was_deleted_without_force: bool,
    entity_present: bool,
    body_ver: u8,
    interface_fp: Fingerprint,
    body_edit_caused_drift: bool,
    last_reconcile_sound: bool,
    drift_reconciled: bool,
}

impl CurationStateModel {
    const fn actual_fp(&self) -> Option<&'static str> {
        if self.entity_present {
            Some(self.interface_fp.as_str())
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum CurationAction {
    LlmEnrichment,
    McpProposeSemanticAnnotations,
    HumanPromoteConcept,
    HumanPromoteBinding,
    HumanRejectConcept { force: bool },
    HumanRejectBinding { force: bool },
    BodyOnlyEdit,
    SignatureEdit,
    RevertSignature,
    EntityDelete,
    DriftReconcile,
}

struct CurationLifecycleModel;

impl CurationLifecycleModel {
    fn apply_automation(state: &CurationStateModel, proposed_label_ver: u8) -> CurationStateModel {
        let mut next = *state;
        let prev_concept = (state.concept_state, state.concept_label_ver);
        if can_automation_modify_concept(state.concept_state) {
            next.concept_state = Some(CurationState::Inferred);
            next.concept_label_ver = proposed_label_ver;
        }
        if prev_concept.0 == Some(CurationState::Curated)
            && (next.concept_state, next.concept_label_ver) != prev_concept
        {
            next.was_overwritten_by_auto = true;
        }

        let prev_binding = (state.binding_state, state.bound_fp, state.drift_state);
        let entity_has_curated_binding = state.binding_state == Some(CurationState::Curated);
        if state.entity_present
            && can_automation_modify_binding(state.binding_state, entity_has_curated_binding)
        {
            next.binding_state = Some(CurationState::Inferred);
            next.bound_fp = Some(state.interface_fp);
            next.drift_state = Some(DriftState::Verified);
            next.drift_reconciled = true;
        }
        if prev_binding.0 == Some(CurationState::Curated)
            && (next.binding_state, next.bound_fp, next.drift_state) != prev_binding
        {
            next.was_overwritten_by_auto = true;
        }
        next
    }
}

impl Model for CurationLifecycleModel {
    type State = CurationStateModel;
    type Action = CurationAction;

    fn init_states(&self) -> Vec<Self::State> {
        vec![CurationStateModel {
            concept_state: None,
            concept_label_ver: 0,
            binding_state: None,
            bound_fp: None,
            drift_state: None,
            was_overwritten_by_auto: false,
            was_deleted_without_force: false,
            entity_present: true,
            body_ver: 0,
            interface_fp: Fingerprint::FpA,
            body_edit_caused_drift: false,
            last_reconcile_sound: true,
            drift_reconciled: true,
        }]
    }

    fn actions(&self, state: &Self::State, actions: &mut Vec<Self::Action>) {
        actions.push(CurationAction::LlmEnrichment);
        actions.push(CurationAction::McpProposeSemanticAnnotations);
        if state.concept_state == Some(CurationState::Inferred) {
            actions.push(CurationAction::HumanPromoteConcept);
        }
        if state.binding_state == Some(CurationState::Inferred) {
            actions.push(CurationAction::HumanPromoteBinding);
        }
        if state.concept_state.is_some() {
            actions.push(CurationAction::HumanRejectConcept { force: false });
            actions.push(CurationAction::HumanRejectConcept { force: true });
        }
        if state.binding_state.is_some() {
            actions.push(CurationAction::HumanRejectBinding { force: false });
            actions.push(CurationAction::HumanRejectBinding { force: true });
            actions.push(CurationAction::DriftReconcile);
        }
        if state.entity_present {
            actions.push(CurationAction::BodyOnlyEdit);
            if state.interface_fp == Fingerprint::FpA {
                actions.push(CurationAction::SignatureEdit);
            } else {
                actions.push(CurationAction::RevertSignature);
            }
            actions.push(CurationAction::EntityDelete);
        }
    }

    fn next_state(&self, state: &Self::State, action: Self::Action) -> Option<Self::State> {
        let mut next = *state;
        match action {
            CurationAction::LlmEnrichment => {
                next = Self::apply_automation(state, 1);
            }
            CurationAction::McpProposeSemanticAnnotations => {
                next = Self::apply_automation(state, 2);
            }
            CurationAction::HumanPromoteConcept => {
                if state.concept_state == Some(CurationState::Inferred) {
                    next.concept_state = Some(CurationState::Curated);
                }
            }
            CurationAction::HumanPromoteBinding => {
                if state.binding_state == Some(CurationState::Inferred) {
                    next.binding_state = Some(CurationState::Curated);
                }
            }
            CurationAction::HumanRejectConcept { force } => {
                if let Some(cur) = state.concept_state {
                    let allowed = can_reject_record(cur, force);
                    if allowed {
                        next.concept_state = None;
                        next.concept_label_ver = 0;
                    }
                    if cur == CurationState::Curated && !force && next.concept_state.is_none() {
                        next.was_deleted_without_force = true;
                    }
                }
            }
            CurationAction::HumanRejectBinding { force } => {
                if let Some(cur) = state.binding_state {
                    let allowed = can_reject_record(cur, force);
                    if allowed {
                        next.binding_state = None;
                        next.bound_fp = None;
                        next.drift_state = None;
                        next.drift_reconciled = true;
                    }
                    if cur == CurationState::Curated && !force && next.binding_state.is_none() {
                        next.was_deleted_without_force = true;
                    }
                }
            }
            CurationAction::BodyOnlyEdit => {
                next.body_ver = 1 - state.body_ver;
                if let Some(bound_fp) = state.bound_fp {
                    let prev_drift = state.drift_state;
                    let (reconciled, changed) =
                        reconcile_binding_drift(state.actual_fp(), bound_fp.as_str(), prev_drift);
                    if state.actual_fp() == Some(bound_fp.as_str())
                        && prev_drift != Some(DriftState::Drifted)
                        && (reconciled != DriftState::Verified || changed)
                    {
                        next.body_edit_caused_drift = true;
                    }
                }
            }
            CurationAction::SignatureEdit => {
                next.interface_fp = Fingerprint::FpB;
                if state.bound_fp.is_some() {
                    next.drift_reconciled = false;
                }
            }
            CurationAction::RevertSignature => {
                next.interface_fp = Fingerprint::FpA;
                if state.bound_fp.is_some() {
                    next.drift_reconciled = false;
                }
            }
            CurationAction::EntityDelete => {
                next.entity_present = false;
                next.body_ver = 0;
                next.interface_fp = Fingerprint::FpA;
                if state.bound_fp.is_some() {
                    next.drift_reconciled = false;
                }
            }
            CurationAction::DriftReconcile => {
                if let Some(bound_fp) = state.bound_fp {
                    let actual_fp = state.actual_fp();
                    let (target, changed) =
                        reconcile_binding_drift(actual_fp, bound_fp.as_str(), state.drift_state);
                    let expected_target = if actual_fp == Some(bound_fp.as_str()) {
                        DriftState::Verified
                    } else {
                        DriftState::Drifted
                    };
                    let expected_changed = if actual_fp == Some(bound_fp.as_str()) {
                        state.drift_state == Some(DriftState::Drifted)
                    } else {
                        state.drift_state != Some(DriftState::Drifted)
                    };
                    let idempotent =
                        reconcile_binding_drift(actual_fp, bound_fp.as_str(), Some(target))
                            == (target, false);
                    next.drift_state = Some(target);
                    next.drift_reconciled = true;
                    next.last_reconcile_sound =
                        target == expected_target && changed == expected_changed && idempotent;
                }
            }
        }
        (next != *state).then_some(next)
    }

    fn properties(&self) -> Vec<Property<Self>> {
        vec![
            Property::always(
                "curated_never_overwritten_by_automation",
                |_, s: &CurationStateModel| !s.was_overwritten_by_auto,
            ),
            Property::always(
                "curated_never_deleted_without_force",
                |_, s: &CurationStateModel| !s.was_deleted_without_force,
            ),
            Property::always(
                "body_only_edit_never_drifts",
                |_, s: &CurationStateModel| !s.body_edit_caused_drift,
            ),
            Property::always(
                "drift_reconciliation_matches_fingerprint_equality",
                |_, s: &CurationStateModel| {
                    if !s.last_reconcile_sound {
                        return false;
                    }
                    if s.drift_reconciled
                        && let Some(bound_fp) = s.bound_fp
                    {
                        let expected = if s.actual_fp() == Some(bound_fp.as_str()) {
                            DriftState::Verified
                        } else {
                            DriftState::Drifted
                        };
                        return s.drift_state == Some(expected);
                    }
                    true
                },
            ),
            Property::sometimes(
                "curated_binding_can_drift_on_signature_change",
                |_, s: &CurationStateModel| {
                    s.binding_state == Some(CurationState::Curated)
                        && s.drift_reconciled
                        && s.drift_state == Some(DriftState::Drifted)
                        && s.entity_present
                },
            ),
            Property::sometimes(
                "curated_binding_can_drift_on_delete",
                |_, s: &CurationStateModel| {
                    s.binding_state == Some(CurationState::Curated)
                        && s.drift_reconciled
                        && s.drift_state == Some(DriftState::Drifted)
                        && !s.entity_present
                },
            ),
        ]
    }
}

#[test]
fn curation_and_drift_lifecycle_model_holds_all_safety_invariants() {
    let start = Instant::now();
    let checker = CurationLifecycleModel.checker().spawn_bfs().join();
    checker.assert_properties();
    let elapsed = start.elapsed();
    let states = checker.unique_state_count();
    assert!(
        states > 0 && states < 50_000,
        "unexpected state count for CurationLifecycleModel: {states}"
    );
    eprintln!("CurationLifecycleModel: {states} unique states in {elapsed:?}");
}

// ---------------------------------------------------------------------------
// Model 3: Change Plan Resolution and Heuristic-Edge Gate
// ---------------------------------------------------------------------------

const PLACEHOLDER_ENTITY_IRI: &str = "urn:grafr:entity:placeholder#BillingService";
const REALIZED_ENTITY_IRI: &str = "urn:grafr:entity:src/billing.rs#BillingService";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum ActualEntityState {
    Absent,
    AtPlaceholder,
    AtRealized,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum EdgeTarget {
    None,
    ToPlaceholder,
    ToRealized,
}

impl EdgeTarget {
    const ALL: [Self; 3] = [Self::None, Self::ToPlaceholder, Self::ToRealized];

    fn matches_endpoint(self, endpoint: &'static str) -> bool {
        matches!(
            (self, endpoint),
            (Self::ToPlaceholder, PLACEHOLDER_ENTITY_IRI) | (Self::ToRealized, REALIZED_ENTITY_IRI)
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct GateEvaluation {
    include_heuristic: bool,
    passed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct CompleteAttempt {
    force: bool,
    succeeded: bool,
    all_satisfied: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct ChangePlanState {
    realized_by_bound: bool,
    require_relation_op: bool,
    forbid_relation_op: bool,
    actual_entity: ActualEntityState,
    resolved_edge: EdgeTarget,
    heuristic_edge: EdgeTarget,
    plan_active: bool,
    last_gate: Option<GateEvaluation>,
    last_complete: Option<CompleteAttempt>,
}

impl ChangePlanState {
    const fn resolved_endpoint(&self) -> &'static str {
        if self.realized_by_bound {
            REALIZED_ENTITY_IRI
        } else {
            PLACEHOLDER_ENTITY_IRI
        }
    }

    fn require_entity_satisfied(&self) -> bool {
        matches!(
            (self.resolved_endpoint(), self.actual_entity),
            (PLACEHOLDER_ENTITY_IRI, ActualEntityState::AtPlaceholder)
                | (REALIZED_ENTITY_IRI, ActualEntityState::AtRealized)
        )
    }

    fn relation_present(&self, include_heuristic: bool) -> bool {
        let endpoint = self.resolved_endpoint();
        let has_resolved = self.resolved_edge.matches_endpoint(endpoint)
            && should_retain_direct_relation(include_heuristic, false, true);
        let has_heuristic = self.heuristic_edge.matches_endpoint(endpoint)
            && should_retain_direct_relation(include_heuristic, true, has_resolved);
        has_resolved || has_heuristic
    }

    fn evaluate_gate(&self, include_heuristic: bool) -> bool {
        let entity_ok = self.require_entity_satisfied();
        let rel_present = self.relation_present(include_heuristic);
        let req_rel_ok = !self.require_relation_op || rel_present;
        let forbid_rel_ok = !self.forbid_relation_op || !rel_present;
        entity_ok && req_rel_ok && forbid_rel_ok
    }

    const fn with_heuristic(self, heuristic_edge: EdgeTarget) -> Self {
        Self {
            heuristic_edge,
            ..self
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum ChangePlanAction {
    BindRealizedBy,
    RealizeEntity(ActualEntityState),
    SetResolvedEdge(EdgeTarget),
    SetHeuristicEdge(EdgeTarget),
    EvaluateGate { include_heuristic: bool },
    CompletePlan { force: bool },
}

struct ChangePlanGateModel;

impl Model for ChangePlanGateModel {
    type State = ChangePlanState;
    type Action = ChangePlanAction;

    fn init_states(&self) -> Vec<Self::State> {
        let mut states = Vec::with_capacity(4);
        for require_relation_op in [false, true] {
            for forbid_relation_op in [false, true] {
                states.push(ChangePlanState {
                    realized_by_bound: false,
                    require_relation_op,
                    forbid_relation_op,
                    actual_entity: ActualEntityState::Absent,
                    resolved_edge: EdgeTarget::None,
                    heuristic_edge: EdgeTarget::None,
                    plan_active: true,
                    last_gate: None,
                    last_complete: None,
                });
            }
        }
        states
    }

    fn actions(&self, state: &Self::State, actions: &mut Vec<Self::Action>) {
        if !state.plan_active {
            return;
        }
        if !state.realized_by_bound {
            actions.push(ChangePlanAction::BindRealizedBy);
        }
        for target in [
            ActualEntityState::Absent,
            ActualEntityState::AtPlaceholder,
            ActualEntityState::AtRealized,
        ] {
            if state.actual_entity != target {
                actions.push(ChangePlanAction::RealizeEntity(target));
            }
        }
        for edge in EdgeTarget::ALL {
            if state.resolved_edge != edge {
                actions.push(ChangePlanAction::SetResolvedEdge(edge));
            }
            if state.heuristic_edge != edge {
                actions.push(ChangePlanAction::SetHeuristicEdge(edge));
            }
        }
        actions.push(ChangePlanAction::EvaluateGate {
            include_heuristic: false,
        });
        actions.push(ChangePlanAction::EvaluateGate {
            include_heuristic: true,
        });
        actions.push(ChangePlanAction::CompletePlan { force: false });
        actions.push(ChangePlanAction::CompletePlan { force: true });
    }

    fn next_state(&self, state: &Self::State, action: Self::Action) -> Option<Self::State> {
        let mut next = *state;
        match action {
            ChangePlanAction::BindRealizedBy => {
                let req_set = BTreeSet::from([BASE_REQ_IRI.to_string()]);
                let binding = QuadRefView {
                    graph_iri: Some(DESIRED_GRAPH_IRI),
                    subject_iri: Some(BASE_REQ_IRI),
                    predicate_iri: REALIZED_BY_IRI,
                    object_iri: Some(REALIZED_ENTITY_IRI),
                };
                if is_valid_realized_by_binding(&binding, &req_set) {
                    next.realized_by_bound = true;
                }
            }
            ChangePlanAction::RealizeEntity(target) => {
                next.actual_entity = target;
            }
            ChangePlanAction::SetResolvedEdge(edge) => {
                next.resolved_edge = edge;
            }
            ChangePlanAction::SetHeuristicEdge(edge) => {
                next.heuristic_edge = edge;
            }
            ChangePlanAction::EvaluateGate { include_heuristic } => {
                next.last_gate = Some(GateEvaluation {
                    include_heuristic,
                    passed: state.evaluate_gate(include_heuristic),
                });
            }
            ChangePlanAction::CompletePlan { force } => {
                let all_satisfied = state.evaluate_gate(false);
                let succeeded = can_complete_change_plan(all_satisfied, force);
                next.last_complete = Some(CompleteAttempt {
                    force,
                    succeeded,
                    all_satisfied,
                });
                if succeeded {
                    next.plan_active = false;
                }
            }
        }
        (next != *state).then_some(next)
    }

    fn properties(&self) -> Vec<Property<Self>> {
        vec![
            Property::always(
                "heuristic_edges_never_flip_default_gate",
                |_, s: &ChangePlanState| {
                    let baseline = s.with_heuristic(EdgeTarget::None).evaluate_gate(false);
                    EdgeTarget::ALL
                        .iter()
                        .all(|&h| s.with_heuristic(h).evaluate_gate(false) == baseline)
                },
            ),
            Property::always(
                "non_forced_complete_requires_all_satisfied",
                |_, s: &ChangePlanState| {
                    if let Some(attempt) = s.last_complete {
                        if !attempt.force && attempt.succeeded && !attempt.all_satisfied {
                            return false;
                        }
                        if attempt.succeeded
                            != can_complete_change_plan(attempt.all_satisfied, attempt.force)
                        {
                            return false;
                        }
                        if !s.plan_active && !attempt.succeeded {
                            return false;
                        }
                    } else if !s.plan_active {
                        return false;
                    }
                    true
                },
            ),
            Property::always(
                "realized_by_resolves_downstream_relation_endpoints",
                |_, s: &ChangePlanState| {
                    if s.realized_by_bound {
                        if s.resolved_endpoint() != REALIZED_ENTITY_IRI {
                            return false;
                        }
                        if s.require_entity_satisfied()
                            != (s.actual_entity == ActualEntityState::AtRealized)
                        {
                            return false;
                        }
                        let expected_default = s.resolved_edge == EdgeTarget::ToRealized;
                        if s.relation_present(false) != expected_default {
                            return false;
                        }
                    } else {
                        if s.resolved_endpoint() != PLACEHOLDER_ENTITY_IRI {
                            return false;
                        }
                        if s.require_entity_satisfied()
                            != (s.actual_entity == ActualEntityState::AtPlaceholder)
                        {
                            return false;
                        }
                        let expected_default = s.resolved_edge == EdgeTarget::ToPlaceholder;
                        if s.relation_present(false) != expected_default {
                            return false;
                        }
                    }
                    true
                },
            ),
            Property::sometimes(
                "heuristic_edge_can_flip_opt_in_require_gate",
                |_, s: &ChangePlanState| {
                    s.require_relation_op
                        && !s.forbid_relation_op
                        && s.require_entity_satisfied()
                        && !s.evaluate_gate(false)
                        && s.evaluate_gate(true)
                },
            ),
            Property::sometimes(
                "heuristic_edge_can_fail_opt_in_forbid_gate",
                |_, s: &ChangePlanState| {
                    !s.require_relation_op
                        && s.forbid_relation_op
                        && s.require_entity_satisfied()
                        && s.evaluate_gate(false)
                        && !s.evaluate_gate(true)
                },
            ),
            Property::sometimes(
                "conflicting_plan_can_only_force_complete",
                |_, s: &ChangePlanState| {
                    !s.plan_active
                        && s.require_relation_op
                        && s.forbid_relation_op
                        && matches!(
                            s.last_complete,
                            Some(CompleteAttempt {
                                force: true,
                                succeeded: true,
                                all_satisfied: false,
                            })
                        )
                },
            ),
        ]
    }
}

#[test]
fn change_plan_and_heuristic_gate_model_holds_all_safety_invariants() {
    let start = Instant::now();
    let checker = ChangePlanGateModel.checker().spawn_bfs().join();
    checker.assert_properties();
    let elapsed = start.elapsed();
    let states = checker.unique_state_count();
    assert!(
        states > 0 && states < 50_000,
        "unexpected state count for ChangePlanGateModel: {states}"
    );
    eprintln!("ChangePlanGateModel: {states} unique states in {elapsed:?}");
}
