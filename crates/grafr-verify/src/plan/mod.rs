//! Ephemeral Change Plan (`urn:grafr:graph:desired` -> `.grafr/desired.trig`) modeling,
//! write-through mutation, closed-loop evaluation, draft staging, and pre-flight simulation.

pub mod draft;
pub mod evaluate;
pub mod model;
pub mod mutate;
pub mod simulate;

pub use draft::{
    PlanActor, PlanDraftStatus, approve_plan_draft, discard_plan_draft, read_plan_draft,
    read_plan_draft_triples, read_plan_draft_with_backend, write_plan_draft,
};
pub use evaluate::{
    ActiveScopeFence, PlanEvalContext, collect_newly_added_public_entities, evaluate_change_plan,
    evaluate_change_plan_from_triples, evaluate_change_plan_with_context,
    extract_required_test_commands, extract_scope_fences_from_triples, summarize_edge_confidence,
    summarize_test_evidence,
};
pub use model::{
    AcceptanceCriterionSpec, AddedPlanOperationReport, BindOperationReport, CompletePlanReport,
    EvaluatedPlanOperation, ForbidEntitySpec, ForbidRelationSpec, FreezeInterfaceSpec,
    IntentSpecInput, PlanBackend, PlanMutation, PlanMutationOutcome, PlanOperationKind,
    PlanStatusReport, RequireContractSpec, RequireEntitySpec, RequireRelationSpec, RequireTestSpec,
    ScopeFenceSpec, ViolatingRelation, normalize_concept_iri, normalize_contract_polarity,
    normalize_entity_kind, normalize_entity_or_endpoint_ref, normalize_relation_kind,
    normalize_role_iri,
};
pub use mutate::{
    add_acceptance_criterion, add_forbid_entity, add_forbid_relation, add_freeze_interface,
    add_intent_spec, add_require_contract, add_require_entity, add_require_relation,
    add_require_test, add_scope_fence, apply_plan_mutation, bind_change_operation,
    build_acceptance_criterion_triples, build_forbid_entity_triples,
    build_freeze_interface_triples, build_intent_spec_triples, build_relation_operation_triples,
    build_require_contract_triples, build_require_entity_triples, build_require_test_triples,
    build_scope_fence_triples, complete_change_plan, remove_change_operation,
};
pub use simulate::{PlanSimulationReport, simulate_change_plan, simulate_change_plan_with_backend};
