//! Pure Draft-vs-Approved Change Plan isolation policy.
//!
//! Enforces that external coding/MCP agents can only propose non-empty Change Plan drafts
//! onto `.grafr/plan-draft.trig` (`PlanSurface::PlanDraft`) and can never promote drafts,
//! discard active plans, or directly mutate `.grafr/desired.trig` (`PlanSurface::ActiveDesired`).

/// Actor initiating a Change Plan lifecycle transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PlanActor {
    ExternalAgent,
    HumanLocal,
}

/// Target surface of a Change Plan lifecycle transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PlanSurface {
    PlanDraft,
    ActiveDesired,
}

/// Requested lifecycle transition on a Change Plan surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PlanTransition {
    ProposeDraft,
    DiscardDraft,
    ApproveDraftToActive,
    MutateActiveDirect,
}

/// Authorization & precondition verdict for a Change Plan transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PlanDraftDecision {
    Allow,
    DenyUnauthorizedActor,
    DenyEmptyDraft,
    DenyActivePlanExists,
}

/// Evaluates whether `actor` may perform `transition` against `surface`.
///
/// Security invariants:
/// - `ExternalAgent` is ONLY permitted `(PlanSurface::PlanDraft, PlanTransition::ProposeDraft)`
///   when `draft_has_ops` is `true` (returning `DenyEmptyDraft` if empty, and `DenyUnauthorizedActor`
///   for every other transition or surface).
/// - `ApproveDraftToActive` requires `HumanLocal`, `draft_has_ops == true`, and
///   `(!active_has_ops || replace_active)`.
/// - `DiscardDraft` and `MutateActiveDirect` require `HumanLocal` on their matching surfaces.
pub const fn evaluate_plan_transition(
    actor: PlanActor,
    surface: PlanSurface,
    transition: PlanTransition,
    draft_has_ops: bool,
    active_has_ops: bool,
    replace_active: bool,
) -> PlanDraftDecision {
    match actor {
        PlanActor::ExternalAgent => match (surface, transition) {
            (PlanSurface::PlanDraft, PlanTransition::ProposeDraft) => {
                if draft_has_ops {
                    PlanDraftDecision::Allow
                } else {
                    PlanDraftDecision::DenyEmptyDraft
                }
            }
            _ => PlanDraftDecision::DenyUnauthorizedActor,
        },
        PlanActor::HumanLocal => match (surface, transition) {
            (PlanSurface::PlanDraft, PlanTransition::ProposeDraft) => {
                if draft_has_ops {
                    PlanDraftDecision::Allow
                } else {
                    PlanDraftDecision::DenyEmptyDraft
                }
            }
            (PlanSurface::PlanDraft, PlanTransition::DiscardDraft) => PlanDraftDecision::Allow,
            (
                PlanSurface::PlanDraft | PlanSurface::ActiveDesired,
                PlanTransition::ApproveDraftToActive,
            ) => {
                if !draft_has_ops {
                    PlanDraftDecision::DenyEmptyDraft
                } else if active_has_ops && !replace_active {
                    PlanDraftDecision::DenyActivePlanExists
                } else {
                    PlanDraftDecision::Allow
                }
            }
            (PlanSurface::ActiveDesired, PlanTransition::MutateActiveDirect) => {
                PlanDraftDecision::Allow
            }
            _ => PlanDraftDecision::DenyUnauthorizedActor,
        },
    }
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    fn any_actor() -> PlanActor {
        if kani::any() {
            PlanActor::ExternalAgent
        } else {
            PlanActor::HumanLocal
        }
    }

    fn any_surface() -> PlanSurface {
        if kani::any() {
            PlanSurface::PlanDraft
        } else {
            PlanSurface::ActiveDesired
        }
    }

    fn any_transition() -> PlanTransition {
        let tag: u8 = kani::any();
        kani::assume(tag < 4);
        match tag {
            0 => PlanTransition::ProposeDraft,
            1 => PlanTransition::DiscardDraft,
            2 => PlanTransition::ApproveDraftToActive,
            _ => PlanTransition::MutateActiveDirect,
        }
    }

    #[kani::proof]
    fn verify_external_agent_isolated_to_non_empty_plan_draft() {
        let actor = any_actor();
        let surface = any_surface();
        let transition = any_transition();
        let draft_has_ops: bool = kani::any();
        let active_has_ops: bool = kani::any();
        let replace_active: bool = kani::any();

        let decision = evaluate_plan_transition(
            actor,
            surface,
            transition,
            draft_has_ops,
            active_has_ops,
            replace_active,
        );

        if actor == PlanActor::ExternalAgent {
            if surface == PlanSurface::ActiveDesired {
                assert_eq!(decision, PlanDraftDecision::DenyUnauthorizedActor);
            }
            if !matches!(transition, PlanTransition::ProposeDraft) {
                assert_eq!(decision, PlanDraftDecision::DenyUnauthorizedActor);
            }
            if decision == PlanDraftDecision::Allow {
                assert_eq!(surface, PlanSurface::PlanDraft);
                assert_eq!(transition, PlanTransition::ProposeDraft);
                assert!(draft_has_ops);
            }
        }
    }

    #[kani::proof]
    fn verify_approve_requires_human_non_empty_draft_and_replace_confirmation() {
        let actor = any_actor();
        let surface = any_surface();
        let draft_has_ops: bool = kani::any();
        let active_has_ops: bool = kani::any();
        let replace_active: bool = kani::any();

        let decision = evaluate_plan_transition(
            actor,
            surface,
            PlanTransition::ApproveDraftToActive,
            draft_has_ops,
            active_has_ops,
            replace_active,
        );

        if actor == PlanActor::ExternalAgent {
            assert_eq!(decision, PlanDraftDecision::DenyUnauthorizedActor);
        } else if !draft_has_ops {
            assert_eq!(decision, PlanDraftDecision::DenyEmptyDraft);
        } else if active_has_ops && !replace_active {
            assert_eq!(decision, PlanDraftDecision::DenyActivePlanExists);
        } else {
            assert_eq!(decision, PlanDraftDecision::Allow);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_agent_can_only_propose_non_empty_draft() {
        for surface in [PlanSurface::PlanDraft, PlanSurface::ActiveDesired] {
            for transition in [
                PlanTransition::ProposeDraft,
                PlanTransition::DiscardDraft,
                PlanTransition::ApproveDraftToActive,
                PlanTransition::MutateActiveDirect,
            ] {
                for draft_has_ops in [false, true] {
                    for active_has_ops in [false, true] {
                        for replace_active in [false, true] {
                            let d = evaluate_plan_transition(
                                PlanActor::ExternalAgent,
                                surface,
                                transition,
                                draft_has_ops,
                                active_has_ops,
                                replace_active,
                            );
                            let expected = match (surface, transition, draft_has_ops) {
                                (PlanSurface::PlanDraft, PlanTransition::ProposeDraft, true) => {
                                    PlanDraftDecision::Allow
                                }
                                (PlanSurface::PlanDraft, PlanTransition::ProposeDraft, false) => {
                                    PlanDraftDecision::DenyEmptyDraft
                                }
                                _ => PlanDraftDecision::DenyUnauthorizedActor,
                            };
                            assert_eq!(d, expected);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn human_approval_enforces_non_empty_draft_and_active_overwrite_guard() {
        assert_eq!(
            evaluate_plan_transition(
                PlanActor::HumanLocal,
                PlanSurface::PlanDraft,
                PlanTransition::ApproveDraftToActive,
                false,
                false,
                true,
            ),
            PlanDraftDecision::DenyEmptyDraft
        );
        assert_eq!(
            evaluate_plan_transition(
                PlanActor::HumanLocal,
                PlanSurface::PlanDraft,
                PlanTransition::ApproveDraftToActive,
                true,
                true,
                false,
            ),
            PlanDraftDecision::DenyActivePlanExists
        );
        assert_eq!(
            evaluate_plan_transition(
                PlanActor::HumanLocal,
                PlanSurface::PlanDraft,
                PlanTransition::ApproveDraftToActive,
                true,
                true,
                true,
            ),
            PlanDraftDecision::Allow
        );
        assert_eq!(
            evaluate_plan_transition(
                PlanActor::HumanLocal,
                PlanSurface::PlanDraft,
                PlanTransition::ApproveDraftToActive,
                true,
                false,
                false,
            ),
            PlanDraftDecision::Allow
        );
        assert_eq!(
            evaluate_plan_transition(
                PlanActor::HumanLocal,
                PlanSurface::PlanDraft,
                PlanTransition::DiscardDraft,
                false,
                true,
                false,
            ),
            PlanDraftDecision::Allow
        );
        assert_eq!(
            evaluate_plan_transition(
                PlanActor::HumanLocal,
                PlanSurface::ActiveDesired,
                PlanTransition::MutateActiveDirect,
                false,
                true,
                false,
            ),
            PlanDraftDecision::Allow
        );
    }
}
