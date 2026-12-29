//! Curation protection, drift reconciliation, heuristic filtering, and Change Plan completion rules.

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CurationState {
    Inferred,
    Curated,
}

impl CurationState {
    /// Parses a curation state string case-insensitively after trimming surrounding whitespace.
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("inferred") {
            Some(Self::Inferred)
        } else if trimmed.eq_ignore_ascii_case("curated") {
            Some(Self::Curated)
        } else {
            None
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Inferred => "inferred",
            Self::Curated => "curated",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DriftState {
    Verified,
    Drifted,
}

impl DriftState {
    /// Parses a drift state string case-insensitively after trimming surrounding whitespace.
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("verified") {
            Some(Self::Verified)
        } else if trimmed.eq_ignore_ascii_case("drifted") {
            Some(Self::Drifted)
        } else {
            None
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Verified => "verified",
            Self::Drifted => "drifted",
        }
    }
}

/// Automation may never overwrite a human-curated Domain Concept.
pub const fn can_automation_modify_concept(existing: Option<CurationState>) -> bool {
    !matches!(existing, Some(CurationState::Curated))
}

/// Automation may never overwrite a curated binding or add competing bindings to a curated entity.
pub const fn can_automation_modify_binding(
    existing_binding: Option<CurationState>,
    entity_has_curated_binding: bool,
) -> bool {
    !entity_has_curated_binding && !matches!(existing_binding, Some(CurationState::Curated))
}

/// Determines whether enrichment may write a fresh `Inferred` binding for an entity
/// (replacing any obsolete `Inferred` binding, or — only when explicitly authorized —
/// replacing a `Drifted` curated binding while strictly preserving any `Verified` curated
/// binding).
pub const fn can_enrichment_modify_binding(
    existing_binding: Option<CurationState>,
    existing_drift: Option<DriftState>,
    entity_has_verified_curated_binding: bool,
    entity_has_drifted_curated_binding: bool,
    allow_drifted_curated_refresh: bool,
) -> bool {
    if entity_has_verified_curated_binding {
        return false;
    }
    if matches!(existing_binding, Some(CurationState::Curated))
        && !matches!(existing_drift, Some(DriftState::Drifted))
    {
        return false;
    }
    if entity_has_drifted_curated_binding
        || matches!(existing_binding, Some(CurationState::Curated))
    {
        return allow_drifted_curated_refresh;
    }
    true
}

/// Rejecting a curated record requires explicit `force = true`.
pub const fn can_reject_record(state: CurationState, force: bool) -> bool {
    force || matches!(state, CurationState::Inferred)
}

/// Reconciles a binding's drift state against the current entity fingerprint in `graph:actual`.
///
/// Returns `(target_state, changed)` where `changed` is `false` whenever no disk write is needed:
/// - Missing or mismatched `actual_fp` transitions to `Drifted`, writing only if not already `Drifted`.
/// - Matching `actual_fp` yields `Verified`, writing only when restoring from `Drifted`.
pub fn reconcile_binding_drift(
    actual_fp: Option<&str>,
    bound_fp: &str,
    current: Option<DriftState>,
) -> (DriftState, bool) {
    if actual_fp != Some(bound_fp) {
        (DriftState::Drifted, current != Some(DriftState::Drifted))
    } else {
        (DriftState::Verified, current == Some(DriftState::Drifted))
    }
}

/// Filters heuristic-tainted edges unless explicitly requested or supported by an allowed path.
pub const fn should_retain_direct_relation(
    include_heuristic: bool,
    is_heuristic_tainted: bool,
    is_supported_by_allowed: bool,
) -> bool {
    include_heuristic || !is_heuristic_tainted || is_supported_by_allowed
}

/// Change Plan completion requires full convergence unless explicitly forced.
pub const fn can_complete_change_plan(all_satisfied: bool, force: bool) -> bool {
    all_satisfied || force
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    fn any_curation_state() -> CurationState {
        if kani::any() {
            CurationState::Inferred
        } else {
            CurationState::Curated
        }
    }

    fn any_opt_curation_state() -> Option<CurationState> {
        if kani::any() {
            Some(any_curation_state())
        } else {
            None
        }
    }

    fn any_opt_drift_state() -> Option<DriftState> {
        let tag: u8 = kani::any();
        kani::assume(tag < 3);
        match tag {
            0 => None,
            1 => Some(DriftState::Verified),
            _ => Some(DriftState::Drifted),
        }
    }

    #[kani::proof]
    fn verify_automation_never_overwrites_curated_concept_or_binding() {
        let concept_state = any_opt_curation_state();
        if concept_state == Some(CurationState::Curated) {
            assert!(!can_automation_modify_concept(concept_state));
        } else {
            assert!(can_automation_modify_concept(concept_state));
        }

        let binding_state = any_opt_curation_state();
        let entity_has_curated: bool = kani::any();
        if binding_state == Some(CurationState::Curated) || entity_has_curated {
            assert!(!can_automation_modify_binding(
                binding_state,
                entity_has_curated
            ));
        } else {
            assert!(can_automation_modify_binding(
                binding_state,
                entity_has_curated
            ));
        }
    }

    #[kani::proof]
    fn verify_enrichment_binding_policy_never_touches_verified_curated_or_unopted_drifted() {
        let existing_binding = any_opt_curation_state();
        let existing_drift = any_opt_drift_state();
        let entity_has_verified_curated: bool = kani::any();
        let entity_has_drifted_curated: bool = kani::any();
        let allow_drifted_curated_refresh: bool = kani::any();

        let allowed = can_enrichment_modify_binding(
            existing_binding,
            existing_drift,
            entity_has_verified_curated,
            entity_has_drifted_curated,
            allow_drifted_curated_refresh,
        );

        if entity_has_verified_curated {
            assert!(!allowed);
        }
        if existing_binding == Some(CurationState::Curated)
            && existing_drift != Some(DriftState::Drifted)
        {
            assert!(!allowed);
        }
        if !allow_drifted_curated_refresh
            && (existing_binding == Some(CurationState::Curated) || entity_has_drifted_curated)
        {
            assert!(!allowed);
        }
        if allow_drifted_curated_refresh
            && !entity_has_verified_curated
            && (existing_binding != Some(CurationState::Curated)
                || existing_drift == Some(DriftState::Drifted))
        {
            assert!(allowed);
        }
    }

    #[kani::proof]
    fn verify_non_forced_reject_never_deletes_curated_record() {
        let state = any_curation_state();
        let force: bool = kani::any();
        let allowed = can_reject_record(state, force);

        if state == CurationState::Curated && !force {
            assert!(!allowed);
        }
        if force || state == CurationState::Inferred {
            assert!(allowed);
        }
    }

    #[kani::proof]
    #[kani::unwind(6)]
    fn verify_drift_reconciliation_sound_and_write_silent_when_unchanged() {
        let actual_tag: u8 = kani::any();
        kani::assume(actual_tag < 3);
        let bound_fp = "fp-a";
        let actual_fp = match actual_tag {
            0 => None,
            1 => Some("fp-a"),
            _ => Some("fp-b"),
        };
        let current = any_opt_drift_state();

        let (next, changed) = reconcile_binding_drift(actual_fp, bound_fp, current);
        if actual_fp == Some(bound_fp) {
            assert_eq!(next, DriftState::Verified);
            assert_eq!(changed, current == Some(DriftState::Drifted));
            if current != Some(DriftState::Drifted) {
                assert!(!changed);
            }
        } else {
            assert_eq!(next, DriftState::Drifted);
            assert_eq!(changed, current != Some(DriftState::Drifted));
            if current == Some(DriftState::Drifted) {
                assert!(!changed);
            }
        }

        // Idempotence: reconciling again with the resulting state performs zero writes.
        let (next2, changed2) = reconcile_binding_drift(actual_fp, bound_fp, Some(next));
        assert_eq!(next2, next);
        assert!(!changed2);
    }

    #[kani::proof]
    fn verify_heuristic_edge_filtering_never_leaks_and_plan_completion_requires_convergence() {
        let include_heuristic: bool = kani::any();
        let is_heuristic_tainted: bool = kani::any();
        let is_supported_by_allowed: bool = kani::any();

        let retain = should_retain_direct_relation(
            include_heuristic,
            is_heuristic_tainted,
            is_supported_by_allowed,
        );
        if !include_heuristic && is_heuristic_tainted && !is_supported_by_allowed {
            assert!(!retain);
        }
        if include_heuristic || !is_heuristic_tainted || is_supported_by_allowed {
            assert!(retain);
        }

        let all_satisfied: bool = kani::any();
        let force: bool = kani::any();
        let can_complete = can_complete_change_plan(all_satisfied, force);
        if !all_satisfied && !force {
            assert!(!can_complete);
        }
        assert_eq!(can_complete, all_satisfied || force);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_parsing_and_formatting_round_trip() {
        assert_eq!(
            CurationState::parse(" Inferred "),
            Some(CurationState::Inferred)
        );
        assert_eq!(
            CurationState::parse("CURATED"),
            Some(CurationState::Curated)
        );
        assert_eq!(CurationState::parse("unknown"), None);
        assert_eq!(CurationState::Inferred.as_str(), "inferred");
        assert_eq!(CurationState::Curated.as_str(), "curated");

        assert_eq!(DriftState::parse("verified"), Some(DriftState::Verified));
        assert_eq!(DriftState::parse(" Drifted "), Some(DriftState::Drifted));
        assert_eq!(DriftState::parse("stale"), None);
        assert_eq!(DriftState::Verified.as_str(), "verified");
        assert_eq!(DriftState::Drifted.as_str(), "drifted");
    }

    #[test]
    fn curation_drift_heuristic_and_completion_policies() {
        assert!(can_automation_modify_concept(None));
        assert!(can_automation_modify_concept(Some(CurationState::Inferred)));
        assert!(!can_automation_modify_concept(Some(CurationState::Curated)));

        assert!(can_automation_modify_binding(
            Some(CurationState::Inferred),
            false
        ));
        assert!(!can_automation_modify_binding(
            Some(CurationState::Curated),
            false
        ));
        assert!(!can_automation_modify_binding(None, true));

        // Enrichment policy: verified curated is always protected; drifted curated requires opt-in.
        assert!(!can_enrichment_modify_binding(
            Some(CurationState::Curated),
            Some(DriftState::Verified),
            true,
            false,
            true
        ));
        assert!(!can_enrichment_modify_binding(
            Some(CurationState::Curated),
            None,
            false,
            false,
            true
        ));
        assert!(!can_enrichment_modify_binding(
            Some(CurationState::Curated),
            Some(DriftState::Drifted),
            false,
            true,
            false
        ));
        assert!(!can_enrichment_modify_binding(
            None, None, false, true, false
        ));
        assert!(can_enrichment_modify_binding(
            Some(CurationState::Curated),
            Some(DriftState::Drifted),
            false,
            true,
            true
        ));
        assert!(can_enrichment_modify_binding(
            Some(CurationState::Inferred),
            Some(DriftState::Drifted),
            false,
            false,
            false
        ));
        assert!(!can_enrichment_modify_binding(
            Some(CurationState::Inferred),
            Some(DriftState::Drifted),
            true,
            true,
            true
        ));
        assert!(can_enrichment_modify_binding(
            None, None, false, false, false
        ));

        assert!(can_reject_record(CurationState::Inferred, false));
        assert!(!can_reject_record(CurationState::Curated, false));
        assert!(can_reject_record(CurationState::Curated, true));

        assert_eq!(
            reconcile_binding_drift(None, "fp", None),
            (DriftState::Drifted, true)
        );
        assert_eq!(
            reconcile_binding_drift(Some("other"), "fp", Some(DriftState::Drifted)),
            (DriftState::Drifted, false)
        );
        assert_eq!(
            reconcile_binding_drift(Some("fp"), "fp", None),
            (DriftState::Verified, false)
        );
        assert_eq!(
            reconcile_binding_drift(Some("fp"), "fp", Some(DriftState::Verified)),
            (DriftState::Verified, false)
        );
        assert_eq!(
            reconcile_binding_drift(Some("fp"), "fp", Some(DriftState::Drifted)),
            (DriftState::Verified, true)
        );

        assert!(!should_retain_direct_relation(false, true, false));
        assert!(should_retain_direct_relation(false, true, true));
        assert!(should_retain_direct_relation(false, false, false));
        assert!(should_retain_direct_relation(true, true, false));

        assert!(!can_complete_change_plan(false, false));
        assert!(can_complete_change_plan(true, false));
        assert!(can_complete_change_plan(false, true));
    }
}
