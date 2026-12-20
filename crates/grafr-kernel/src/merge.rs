//! Three-way RDF set-merge algebra and single-valued functional-property conflict detection.
//!
//! Computes `M = (A \ O) ∪ (B \ O) ∪ (A ∩ B)` deterministically using ordered sets and flags
//! contradictory branch mutations or post-merge cardinality violations (`|M(k)| > 1`) on every
//! authoritative functional predicate slot.

use std::collections::{BTreeMap, BTreeSet};

use crate::{GR_NAMESPACE, PROV_NAMESPACE, SHACL_NAMESPACE, SKOS_NAMESPACE};

pub const SINGLE_VALUED_GR_LOCAL_NAMES: &[&str] = &[
    "boundConcept",
    "curationState",
    "driftState",
    "entityKind",
    "hasParseError",
    "intentPrompt",
    "interfaceFingerprint",
    "language",
    "qualifiedName",
    "realizedBy",
    "relationKind",
    "relationPredicate",
    "relationSource",
    "relationTarget",
    "repoPath",
    "resolutionConfidence",
    "sourceEntity",
    "subjectEntity",
    "targetEntity",
];

pub const SINGLE_VALUED_SHACL_LOCAL_NAMES: &[&str] = &[
    "ask",
    "maxCount",
    "minCount",
    "namespace",
    "path",
    "prefix",
    "select",
    "severity",
];

pub const SINGLE_VALUED_PROV_LOCAL_NAMES: &[&str] = &["generatedAtTime"];

pub const LANGUAGE_SCOPED_SKOS_LOCAL_NAMES: &[&str] = &["definition", "prefLabel"];

/// Returns `true` if `pred` is unconditionally single-valued (either dynamically declared as
/// `owl:FunctionalProperty` or listed in the authoritative Grafr/SHACL/PROV functional sets).
pub fn is_unconditionally_functional_predicate(
    pred: &str,
    dynamic_functional: &BTreeSet<String>,
) -> bool {
    if dynamic_functional.contains(pred) {
        return true;
    }
    if let Some(local) = pred.strip_prefix(GR_NAMESPACE) {
        return SINGLE_VALUED_GR_LOCAL_NAMES.contains(&local);
    }
    if let Some(local) = pred.strip_prefix(SHACL_NAMESPACE) {
        return SINGLE_VALUED_SHACL_LOCAL_NAMES.contains(&local);
    }
    if let Some(local) = pred.strip_prefix(PROV_NAMESPACE) {
        return SINGLE_VALUED_PROV_LOCAL_NAMES.contains(&local);
    }
    false
}

/// Returns `true` if `pred` is a language-scoped functional SKOS literal predicate.
pub fn is_language_scoped_skos_predicate(pred: &str) -> bool {
    pred.strip_prefix(SKOS_NAMESPACE)
        .is_some_and(|local| LANGUAGE_SCOPED_SKOS_LOCAL_NAMES.contains(&local))
}

const fn is_in_three_way_merge(in_o: bool, in_a: bool, in_b: bool) -> bool {
    (in_a && !in_o) || (in_b && !in_o) || (in_a && in_b)
}

const fn slot_has_conflict(a_eq_o: bool, b_eq_o: bool, a_eq_b: bool, merged_len: usize) -> bool {
    (!a_eq_o && !b_eq_o && !a_eq_b) || merged_len > 1
}

/// Computes canonical sorted, deduplicated 3-way set merge `M = (A \ O) ∪ (B \ O) ∪ (A ∩ B)`.
pub fn three_way_set_merge<S: Ord + Clone>(base: &[S], ours: &[S], theirs: &[S]) -> Vec<S> {
    let set_o: BTreeSet<&S> = base.iter().collect();
    let set_a: BTreeSet<&S> = ours.iter().collect();
    let set_b: BTreeSet<&S> = theirs.iter().collect();

    let mut universe: BTreeSet<&S> = BTreeSet::new();
    universe.extend(set_o.iter().copied());
    universe.extend(set_a.iter().copied());
    universe.extend(set_b.iter().copied());

    let mut merged = Vec::new();
    for item in universe {
        if is_in_three_way_merge(
            set_o.contains(&item),
            set_a.contains(&item),
            set_b.contains(&item),
        ) {
            merged.push(item.clone());
        }
    }
    merged
}

/// Details of a contradictory mutation or cardinality violation on a functional slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionalSlotConflict<K, V> {
    pub key: K,
    pub base_values: Vec<V>,
    pub ours_values: Vec<V>,
    pub theirs_values: Vec<V>,
}

/// Detects contradictory 3-way mutations or post-merge cardinality violations (`|M(k)| > 1`)
/// across the sorted union of keys from `map_o`, `map_a`, and `map_b`.
pub fn detect_functional_slot_conflicts<K: Ord + Clone, V: Ord + Clone>(
    map_o: &BTreeMap<K, Vec<V>>,
    map_a: &BTreeMap<K, Vec<V>>,
    map_b: &BTreeMap<K, Vec<V>>,
    map_m: &BTreeMap<K, Vec<V>>,
) -> Vec<FunctionalSlotConflict<K, V>> {
    let mut all_keys: BTreeSet<K> = BTreeSet::new();
    all_keys.extend(map_o.keys().cloned());
    all_keys.extend(map_a.keys().cloned());
    all_keys.extend(map_b.keys().cloned());

    let mut conflicts = Vec::new();
    for key in all_keys {
        let vals_o = map_o.get(&key).map(Vec::as_slice).unwrap_or(&[]);
        let vals_a = map_a.get(&key).map(Vec::as_slice).unwrap_or(&[]);
        let vals_b = map_b.get(&key).map(Vec::as_slice).unwrap_or(&[]);
        let vals_m = map_m.get(&key).map(Vec::as_slice).unwrap_or(&[]);

        if slot_has_conflict(
            vals_a == vals_o,
            vals_b == vals_o,
            vals_a == vals_b,
            vals_m.len(),
        ) {
            conflicts.push(FunctionalSlotConflict {
                key,
                base_values: vals_o.to_vec(),
                ours_values: vals_a.to_vec(),
                theirs_values: vals_b.to_vec(),
            });
        }
    }
    conflicts
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    const fn three_way_merge_mask(o: u8, a: u8, b: u8) -> u8 {
        (a & !o) | (b & !o) | (a & b)
    }

    #[kani::proof]
    fn verify_three_way_merge_symmetry_identity_and_idempotence() {
        let o: u8 = kani::any();
        let a: u8 = kani::any();
        let b: u8 = kani::any();

        // Commutativity (branch symmetry).
        assert_eq!(three_way_merge_mask(o, a, b), three_way_merge_mask(o, b, a));
        // Identity (unchanged branch yields the other branch).
        assert_eq!(three_way_merge_mask(o, o, b), b);
        assert_eq!(three_way_merge_mask(o, a, o), a);
        // Idempotence (identical branches yield that branch).
        assert_eq!(three_way_merge_mask(o, a, a), a);
        // No edits preserves base.
        assert_eq!(three_way_merge_mask(o, o, o), o);
    }

    #[kani::proof]
    #[kani::unwind(9)]
    fn verify_three_way_merge_exact_set_algebra_membership() {
        let o: u8 = kani::any();
        let a: u8 = kani::any();
        let b: u8 = kani::any();
        let m = three_way_merge_mask(o, a, b);

        for bit in 0u8..8 {
            let mask = 1u8 << bit;
            let in_o = (o & mask) != 0;
            let in_a = (a & mask) != 0;
            let in_b = (b & mask) != 0;
            let in_m = (m & mask) != 0;

            assert_eq!(in_m, is_in_three_way_merge(in_o, in_a, in_b));
            if in_o && (!in_a || !in_b) {
                assert!(!in_m);
            }
            if !in_o && (in_a || in_b) {
                assert!(in_m);
            }
            if in_o && in_a && in_b {
                assert!(in_m);
            }
        }
    }

    #[kani::proof]
    fn verify_functional_merge_postcondition_cardinality_at_most_one() {
        let o: u8 = kani::any();
        let a: u8 = kani::any();
        let b: u8 = kani::any();
        kani::assume(o < 16 && a < 16 && b < 16);

        let m = three_way_merge_mask(o, a, b);
        let conflict = slot_has_conflict(a == o, b == o, a == b, m.count_ones() as usize);
        if !conflict {
            assert!(m.count_ones() <= 1);
        }
    }

    #[kani::proof]
    fn verify_functional_merge_conflict_completeness_on_contradictory_edits() {
        let o: u8 = kani::any();
        let a: u8 = kani::any();
        let b: u8 = kani::any();
        kani::assume(o < 16 && a < 16 && b < 16);

        let m = three_way_merge_mask(o, a, b);
        let conflict = slot_has_conflict(a == o, b == o, a == b, m.count_ones() as usize);

        if a != o && b != o && a != b {
            assert!(conflict);
        }
        if o.count_ones() <= 1 && a.count_ones() <= 1 && b.count_ones() <= 1 && !conflict {
            assert!(a == b || a == o || b == o);
            if a == b {
                assert_eq!(m, a);
            } else if a == o {
                assert_eq!(m, b);
            } else {
                assert_eq!(m, a);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn predicate_classification_matches_authoritative_sets() {
        let mut dyn_fn = BTreeSet::new();
        dyn_fn.insert("https://example.org/custom".to_string());

        assert!(is_unconditionally_functional_predicate(
            "https://example.org/custom",
            &dyn_fn
        ));
        assert!(is_unconditionally_functional_predicate(
            &format!("{GR_NAMESPACE}realizedBy"),
            &dyn_fn
        ));
        assert!(is_unconditionally_functional_predicate(
            &format!("{SHACL_NAMESPACE}minCount"),
            &dyn_fn
        ));
        assert!(is_unconditionally_functional_predicate(
            &format!("{PROV_NAMESPACE}generatedAtTime"),
            &dyn_fn
        ));
        assert!(!is_unconditionally_functional_predicate(
            &format!("{SKOS_NAMESPACE}prefLabel"),
            &dyn_fn
        ));
        assert!(is_language_scoped_skos_predicate(&format!(
            "{SKOS_NAMESPACE}prefLabel"
        )));
        assert!(is_language_scoped_skos_predicate(&format!(
            "{SKOS_NAMESPACE}definition"
        )));
        assert!(!is_language_scoped_skos_predicate(&format!(
            "{SKOS_NAMESPACE}altLabel"
        )));
    }

    #[test]
    fn three_way_set_merge_and_conflict_detection_work() {
        let base = vec![1, 2, 3];
        let ours = vec![2, 3, 4]; // deleted 1, added 4
        let theirs = vec![1, 3, 5]; // deleted 2, added 5
        assert_eq!(three_way_set_merge(&base, &ours, &theirs), vec![3, 4, 5]);

        let mut map_o = BTreeMap::new();
        let mut map_a = BTreeMap::new();
        let mut map_b = BTreeMap::new();
        let mut map_m = BTreeMap::new();

        map_o.insert("k_conflict", vec!["v0"]);
        map_a.insert("k_conflict", vec!["v1"]);
        map_b.insert("k_conflict", vec!["v2"]);
        map_m.insert("k_conflict", vec!["v1", "v2"]);

        map_o.insert("k_clean", vec!["v0"]);
        map_a.insert("k_clean", vec!["v1"]);
        map_b.insert("k_clean", vec!["v0"]);
        map_m.insert("k_clean", vec!["v1"]);

        let conflicts = detect_functional_slot_conflicts(&map_o, &map_a, &map_b, &map_m);
        assert_eq!(
            conflicts,
            vec![FunctionalSlotConflict {
                key: "k_conflict",
                base_values: vec!["v0"],
                ours_values: vec!["v1"],
                theirs_values: vec!["v2"],
            }]
        );
    }
}
