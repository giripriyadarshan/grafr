//! Architectural k-hop neighborhood queries, SKOS DomainConcept search, and active
//! Change Plan reconciliation context assembly across Grafr's five Named Graphs.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::Path;

use grafr_core::iri::{
    GR_NAMESPACE, GraphKind, PROV_NAMESPACE, RDF_TYPE_IRI, RDFS_NAMESPACE, SHACL_NAMESPACE,
    SKOS_NAMESPACE, code_entity_iri, domain_concept_iri, normalize_repo_path,
};
use grafr_core::rdf::parse_canonical_turtle;
use grafr_core::store::GrafrStore;
use grafr_verify::plan::{
    EvaluatedPlanOperation, PlanOperationKind, evaluate_change_plan_from_triples,
};
use oxrdf::{NamedOrBlankNode, Term, Triple};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DomainConceptDetail {
    pub concept_iri: String,
    pub pref_label: String,
    pub alt_labels: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub definition: Option<String>,
    pub broader_iris: Vec<String>,
    pub curation_state: String,
    pub bound_entity_count: usize,
    pub bound_entities: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DomainConceptsListReport {
    pub total_count: usize,
    pub concepts: Vec<DomainConceptDetail>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextBindingSummary {
    pub binding_iri: String,
    pub concept_iri: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub concept_pref_label: Option<String>,
    pub curation_state: String,
    pub drift_state: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub interface_fingerprint: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attributed_to: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rationale: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextEntitySummary {
    pub entity_iri: String,
    pub entity_kind: String,
    pub repo_path: String,
    pub qualified_name: String,
    pub language: String,
    pub visibility: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub signature: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub interface_fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_line: Option<u32>,
    pub architectural_roles: Vec<String>,
    pub contract_keys: Vec<String>,
    pub semantic_bindings: Vec<ContextBindingSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextExternalSymbolSummary {
    pub symbol_iri: String,
    pub ecosystem: String,
    pub package_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub qualified_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ContextRelationSummary {
    pub source_iri: String,
    pub target_iri: String,
    pub relation_kind: String,
    pub resolution_confidence: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ContextContractLink {
    pub source_iri: String,
    pub target_iri: String,
    pub shared_contract_keys: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct AffectedCallerSummary {
    pub entity_iri: String,
    pub entity_kind: String,
    pub repo_path: String,
    pub qualified_name: String,
    pub signature: String,
    pub relation_kind: String,
    pub target_iri: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticContextReport {
    pub target: String,
    pub resolved_target_kind: String,
    pub hops: usize,
    pub include_heuristic: bool,
    pub detail_level: String,
    pub max_entities: usize,
    pub truncated: bool,
    pub total_matching_entities: usize,
    pub omitted_entity_count: usize,
    pub seed_entities: Vec<String>,
    pub entities: Vec<ContextEntitySummary>,
    pub external_symbols: Vec<ContextExternalSymbolSummary>,
    pub relations: Vec<ContextRelationSummary>,
    pub contract_links: Vec<ContextContractLink>,
    pub inbound_callers: Vec<AffectedCallerSummary>,
    pub domain_concepts: Vec<DomainConceptDetail>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchitecturalInvariantSummary {
    pub shape_iri: String,
    pub relative_file: String,
    pub target_classes: Vec<String>,
    pub messages: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReconciliationPlanReport {
    pub active: bool,
    pub all_satisfied: bool,
    pub include_heuristic: bool,
    pub total_operations: usize,
    pub satisfied_count: usize,
    pub unsatisfied_count: usize,
    pub unsatisfied_operations: Vec<EvaluatedPlanOperation>,
    pub satisfied_operations: Vec<EvaluatedPlanOperation>,
    pub intent_specs: Vec<EvaluatedPlanOperation>,
    pub affected_callers: Vec<AffectedCallerSummary>,
    pub domain_concepts: Vec<DomainConceptDetail>,
    pub architectural_invariants: Vec<ArchitecturalInvariantSummary>,
}

pub fn list_domain_concepts_in_store(
    store: &GrafrStore,
    query: Option<&str>,
    curation_state: Option<&str>,
) -> Result<DomainConceptsListReport, String> {
    let vocab_triples = collect_triples(store, GraphKind::Vocabulary)?;
    let semantic_triples = collect_triples(store, GraphKind::Semantic)?;

    let all_concepts = build_concept_details(&vocab_triples, &semantic_triples);
    let q_lower = query
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    let state_lower = curation_state
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);

    let concepts: Vec<DomainConceptDetail> = all_concepts
        .into_values()
        .filter(|c| {
            if let Some(ref st) = state_lower
                && !c.curation_state.eq_ignore_ascii_case(st)
            {
                return false;
            }
            if let Some(ref q) = q_lower {
                let matches_iri = c.concept_iri.to_ascii_lowercase().contains(q);
                let matches_pref = c.pref_label.to_ascii_lowercase().contains(q);
                let matches_alt = c
                    .alt_labels
                    .iter()
                    .any(|a| a.to_ascii_lowercase().contains(q));
                let matches_def = c
                    .definition
                    .as_ref()
                    .is_some_and(|d| d.to_ascii_lowercase().contains(q));
                return matches_iri || matches_pref || matches_alt || matches_def;
            }
            true
        })
        .collect();

    Ok(DomainConceptsListReport {
        total_count: concepts.len(),
        concepts,
    })
}

pub const DEFAULT_CONTEXT_MAX_ENTITIES: usize = 60;
pub const MAX_CONTEXT_ENTITIES_CAP: usize = 250;

pub fn get_semantic_context_in_store(
    store: &GrafrStore,
    raw_target: &str,
    requested_hops: usize,
    include_heuristic: bool,
) -> Result<SemanticContextReport, String> {
    get_semantic_context_in_store_with_options(
        store,
        raw_target,
        requested_hops,
        include_heuristic,
        None,
        None,
    )
}

pub fn get_semantic_context_in_store_with_options(
    store: &GrafrStore,
    raw_target: &str,
    requested_hops: usize,
    include_heuristic: bool,
    detail_level: Option<&str>,
    max_entities: Option<usize>,
) -> Result<SemanticContextReport, String> {
    let trimmed_target = raw_target.trim();
    if trimmed_target.is_empty() {
        return Err("`target` must not be empty".to_string());
    }

    let detail_mode = match detail_level.map(str::trim).filter(|s| !s.is_empty()) {
        None => "full",
        Some(raw) if raw.eq_ignore_ascii_case("full") => "full",
        Some(raw) if raw.eq_ignore_ascii_case("summary") => "summary",
        Some(other) => {
            return Err(format!(
                "invalid detail_level '{other}'; expected \"summary\" or \"full\""
            ));
        }
    };
    let entity_budget = max_entities
        .unwrap_or(DEFAULT_CONTEXT_MAX_ENTITIES)
        .clamp(1, MAX_CONTEXT_ENTITIES_CAP);

    let hops = requested_hops.min(5);
    let vocab_triples = collect_triples(store, GraphKind::Vocabulary)?;
    let semantic_triples = collect_triples(store, GraphKind::Semantic)?;
    let actual_triples = collect_triples(store, GraphKind::Actual)?;
    let desired_triples = collect_triples(store, GraphKind::Desired)?;

    let concepts_by_iri = build_concept_details(&vocab_triples, &semantic_triples);
    let bindings_by_entity = build_bindings_by_entity(&semantic_triples, &concepts_by_iri);
    let snapshot = GraphNeighborhoodSnapshot::build(&actual_triples, include_heuristic);
    let plan_targets = collect_active_plan_target_iris(&desired_triples, &snapshot);

    // Resolve target into `(resolved_target_kind, seed_entities, extra_concept_iri)`.
    let candidate_concept_iri = if trimmed_target.starts_with("urn:grafr:concept:") {
        Some(trimmed_target.to_string())
    } else if !trimmed_target.contains('/')
        && !trimmed_target.contains('#')
        && !trimmed_target.starts_with("urn:")
    {
        let slug_iri = domain_concept_iri(trimmed_target).as_str().to_string();
        concepts_by_iri.contains_key(&slug_iri).then_some(slug_iri)
    } else {
        None
    };

    let (resolved_target_kind, mut seed_entities, seed_concept_iri) = if let Some(c_iri) =
        candidate_concept_iri
        && let Some(concept) = concepts_by_iri.get(&c_iri)
    {
        let mut seeds: BTreeSet<String> = concept
            .bound_entities
            .iter()
            .filter(|e| snapshot.entities.contains_key(*e))
            .cloned()
            .collect();
        // Also include entities bound to direct narrower child concepts of `c_iri`.
        for child in concepts_by_iri.values() {
            if child.broader_iris.contains(&c_iri) {
                for ent in &child.bound_entities {
                    if snapshot.entities.contains_key(ent) {
                        seeds.insert(ent.clone());
                    }
                }
            }
        }
        (
            "domain_concept".to_string(),
            seeds.into_iter().collect::<Vec<_>>(),
            Some(c_iri),
        )
    } else {
        let direct_entity = if snapshot.entities.contains_key(trimmed_target)
            || snapshot.external_symbols.contains_key(trimmed_target)
        {
            Some(trimmed_target.to_string())
        } else if let Some((p, sym)) = trimmed_target.split_once('#') {
            let candidate = code_entity_iri(p, sym).as_str().to_string();
            snapshot
                .entities
                .contains_key(&candidate)
                .then_some(candidate)
        } else {
            None
        };

        if let Some(ent_iri) = direct_entity {
            let mut seeds = vec![ent_iri.clone()];
            if let Some(children) = snapshot.module_defines.get(&ent_iri) {
                for child in children {
                    if !seeds.contains(child) {
                        seeds.push(child.clone());
                    }
                }
            }
            ("code_entity".to_string(), seeds, None)
        } else {
            let norm_path = normalize_repo_path(trimmed_target);
            let dir_prefix = format!("{norm_path}/");
            let path_matches: Vec<String> = snapshot
                .entities
                .values()
                .filter(|e| e.repo_path == norm_path || e.repo_path.starts_with(&dir_prefix))
                .map(|e| e.entity_iri.clone())
                .collect();

            if path_matches.is_empty() {
                return Err(format!(
                    "target '{trimmed_target}' did not match any DomainConcept, CodeEntity, or repository path"
                ));
            }
            ("repo_path".to_string(), path_matches, None)
        }
    };

    seed_entities.sort();
    seed_entities.dedup();
    let seed_set: BTreeSet<String> = seed_entities.iter().cloned().collect();

    // Bidirectional k-hop BFS across StructuralRelations and cross-boundary ContractLinks.
    let mut visited: BTreeSet<String> = seed_set.clone();
    let mut hop_distance: BTreeMap<String, usize> =
        seed_entities.iter().map(|s| (s.clone(), 0usize)).collect();
    let mut queue: VecDeque<(String, usize)> =
        seed_entities.iter().map(|s| (s.clone(), 0usize)).collect();

    while let Some((curr, depth)) = queue.pop_front() {
        if depth >= hops {
            continue;
        }
        if let Some(neighbors) = snapshot.adjacency.get(&curr) {
            for next in neighbors {
                if visited.insert(next.clone()) {
                    hop_distance.insert(next.clone(), depth + 1);
                    queue.push_back((next.clone(), depth + 1));
                }
            }
        }
    }

    let mut contract_link_entities = BTreeSet::new();
    for link in &snapshot.contract_links {
        contract_link_entities.insert(link.source_iri.clone());
        contract_link_entities.insert(link.target_iri.clone());
    }

    // Rank matching CodeEntities deterministically:
    // 0: seed entities
    // 1: public Endpoint / DataStore / exported TypeDefinition facades
    // 2: active Change Plan targets
    // 3: entities participating in ContractLinks or declaring contractKeys
    // 4: remaining k-hop neighbors
    let mut ranked_iris: Vec<((u8, u8, usize, String), String)> = Vec::new();
    for iri in &visited {
        let Some(raw_ent) = snapshot.entities.get(iri) else {
            continue;
        };
        let is_seed = seed_set.contains(iri);
        let is_public_boundary = raw_ent.entity_kind == "DataStore"
            || (raw_ent.visibility.eq_ignore_ascii_case("public")
                && matches!(
                    raw_ent.entity_kind.as_str(),
                    "Endpoint" | "DataStore" | "TypeDefinition"
                ));
        let is_plan_target = plan_targets.contains(iri);
        let has_contract =
            contract_link_entities.contains(iri) || !raw_ent.contract_keys.is_empty();

        let (tier, sub_tier) = if is_seed {
            (0u8, 0u8)
        } else if is_public_boundary {
            let sub = if matches!(raw_ent.entity_kind.as_str(), "Endpoint" | "DataStore") {
                0
            } else {
                1
            };
            (1u8, sub)
        } else if is_plan_target {
            (2u8, 0u8)
        } else if has_contract {
            (3u8, 0u8)
        } else {
            (4u8, 0u8)
        };
        let dist = hop_distance.get(iri).copied().unwrap_or(hops);
        ranked_iris.push(((tier, sub_tier, dist, iri.clone()), iri.clone()));
    }
    ranked_iris.sort_by(|a, b| a.0.cmp(&b.0));

    let total_matching_entities = ranked_iris.len();
    let kept_iris: Vec<String> = ranked_iris
        .into_iter()
        .take(entity_budget)
        .map(|(_, iri)| iri)
        .collect();
    let omitted_entity_count = total_matching_entities.saturating_sub(kept_iris.len());
    let truncated = omitted_entity_count > 0;
    let kept_entity_set: BTreeSet<String> = kept_iris.iter().cloned().collect();

    let is_summary = detail_mode == "summary";
    let mut entities = Vec::with_capacity(kept_iris.len());
    let mut referenced_concepts = BTreeSet::new();
    if let Some(c_iri) = seed_concept_iri {
        referenced_concepts.insert(c_iri);
    }

    for iri in &kept_iris {
        if let Some(raw_ent) = snapshot.entities.get(iri) {
            let mut bindings = bindings_by_entity.get(iri).cloned().unwrap_or_default();
            for b in &bindings {
                referenced_concepts.insert(b.concept_iri.clone());
            }
            if is_summary {
                for b in &mut bindings {
                    b.interface_fingerprint.clear();
                    b.attributed_to = None;
                    b.rationale = None;
                }
            }
            let mut summary = raw_ent.to_summary(bindings);
            if is_summary {
                summary.signature.clear();
                summary.interface_fingerprint.clear();
                summary.doc_summary = None;
                summary.start_line = None;
                summary.end_line = None;
            }
            entities.push(summary);
        }
    }

    let kept_external_set: BTreeSet<String> = visited
        .iter()
        .filter(|iri| {
            snapshot.external_symbols.contains_key(*iri)
                && (seed_set.contains(*iri)
                    || !truncated
                    || snapshot.relations.iter().any(|r| {
                        (r.source_iri == **iri && kept_entity_set.contains(&r.target_iri))
                            || (r.target_iri == **iri && kept_entity_set.contains(&r.source_iri))
                    }))
        })
        .cloned()
        .collect();

    let external_symbols: Vec<ContextExternalSymbolSummary> = kept_external_set
        .iter()
        .filter_map(|iri| snapshot.external_symbols.get(iri).cloned())
        .collect();

    let endpoint_allowed =
        |iri: &str| -> bool { kept_entity_set.contains(iri) || kept_external_set.contains(iri) };

    let relations: Vec<ContextRelationSummary> = snapshot
        .relations
        .iter()
        .filter(|r| endpoint_allowed(&r.source_iri) && endpoint_allowed(&r.target_iri))
        .cloned()
        .collect();

    let contract_links: Vec<ContextContractLink> = snapshot
        .contract_links
        .iter()
        .filter(|c| endpoint_allowed(&c.source_iri) && endpoint_allowed(&c.target_iri))
        .cloned()
        .collect();

    // Collect explicit inbound callers into `seed_entities`.
    let inbound_callers = snapshot.collect_inbound_callers(&seed_set);

    let domain_concepts: Vec<DomainConceptDetail> = referenced_concepts
        .into_iter()
        .filter_map(|c_iri| concepts_by_iri.get(&c_iri).cloned())
        .collect();

    Ok(SemanticContextReport {
        target: trimmed_target.to_string(),
        resolved_target_kind,
        hops,
        include_heuristic,
        detail_level: detail_mode.to_string(),
        max_entities: entity_budget,
        truncated,
        total_matching_entities,
        omitted_entity_count,
        seed_entities,
        entities,
        external_symbols,
        relations,
        contract_links,
        inbound_callers,
        domain_concepts,
    })
}

pub fn get_reconciliation_plan_in_store(
    worktree_root: &Path,
    store: &GrafrStore,
    include_heuristic: bool,
) -> Result<ReconciliationPlanReport, String> {
    if store
        .is_graph_empty(GraphKind::Desired)
        .map_err(|e| e.to_string())?
    {
        return Ok(ReconciliationPlanReport {
            active: false,
            all_satisfied: true,
            include_heuristic,
            total_operations: 0,
            satisfied_count: 0,
            unsatisfied_count: 0,
            unsatisfied_operations: Vec::new(),
            satisfied_operations: Vec::new(),
            intent_specs: Vec::new(),
            affected_callers: Vec::new(),
            domain_concepts: Vec::new(),
            architectural_invariants: load_architectural_invariants(worktree_root)?,
        });
    }

    let desired_triples = collect_triples(store, GraphKind::Desired)?;
    let actual_triples = collect_triples(store, GraphKind::Actual)?;
    let vocab_triples = collect_triples(store, GraphKind::Vocabulary)?;
    let semantic_triples = collect_triples(store, GraphKind::Semantic)?;

    let plan_status =
        evaluate_change_plan_from_triples(&desired_triples, &actual_triples, include_heuristic);

    let mut unsatisfied_operations = Vec::new();
    let mut satisfied_operations = Vec::new();
    let mut intent_specs = Vec::new();
    let mut referenced_concepts = BTreeSet::new();
    let mut focal_patterns = BTreeSet::new();

    for op in &plan_status.operations {
        if op.kind == PlanOperationKind::IntentSpec {
            intent_specs.push(op.clone());
        }
        if op.satisfied {
            satisfied_operations.push(op.clone());
        } else {
            unsatisfied_operations.push(op.clone());
        }

        if let Some(ref c) = op.bound_concept {
            referenced_concepts.insert(c.clone());
        }
        for endpoint in [
            op.target_entity.as_deref(),
            op.realized_by.as_deref(),
            op.resolved_entity_iri.as_deref(),
            op.relation_source.as_deref(),
            op.resolved_source_iri.as_deref(),
            op.relation_target.as_deref(),
            op.resolved_target_iri.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            if endpoint.starts_with("urn:grafr:entity:") {
                focal_patterns.insert(endpoint.to_string());
            }
        }
        for v in &op.violating_relations {
            focal_patterns.insert(v.source_iri.clone());
            focal_patterns.insert(v.target_iri.clone());
        }
    }

    let concepts_by_iri = build_concept_details(&vocab_triples, &semantic_triples);
    let bindings_by_entity = build_bindings_by_entity(&semantic_triples, &concepts_by_iri);
    let snapshot = GraphNeighborhoodSnapshot::build(&actual_triples, include_heuristic);

    let mut focal_entities = BTreeSet::new();
    for ent_iri in snapshot.entities.keys() {
        if focal_patterns
            .iter()
            .any(|pat| matches_iri_or_module_prefix(ent_iri, pat))
        {
            focal_entities.insert(ent_iri.clone());
        }
    }

    let mut affected_callers_set: BTreeSet<AffectedCallerSummary> = snapshot
        .collect_inbound_callers(&focal_entities)
        .into_iter()
        .collect();

    // Also include direct relation_source entities participating in RequireRelation / ForbidRelation
    // even when their target RequireEntity does not yet exist in `graph:actual`!
    for op in &plan_status.operations {
        let src_candidate = op
            .resolved_source_iri
            .as_deref()
            .or(op.relation_source.as_deref());
        let dst_candidate = op
            .resolved_target_iri
            .as_deref()
            .or(op.relation_target.as_deref())
            .unwrap_or("");
        if let Some(src_pat) = src_candidate {
            for (ent_iri, ent) in &snapshot.entities {
                if ent.entity_kind != "Module" && matches_iri_or_module_prefix(ent_iri, src_pat) {
                    affected_callers_set.insert(AffectedCallerSummary {
                        entity_iri: ent.entity_iri.clone(),
                        entity_kind: ent.entity_kind.clone(),
                        repo_path: ent.repo_path.clone(),
                        qualified_name: ent.qualified_name.clone(),
                        signature: ent.signature.clone(),
                        relation_kind: op
                            .relation_kind
                            .clone()
                            .unwrap_or_else(|| "dependsOn".to_string()),
                        target_iri: dst_candidate.to_string(),
                    });
                }
            }
        }
    }

    let affected_callers: Vec<AffectedCallerSummary> = affected_callers_set.into_iter().collect();

    for ent_iri in &focal_entities {
        if let Some(bindings) = bindings_by_entity.get(ent_iri) {
            for b in bindings {
                referenced_concepts.insert(b.concept_iri.clone());
            }
        }
    }
    for caller in &affected_callers {
        if let Some(bindings) = bindings_by_entity.get(&caller.entity_iri) {
            for b in bindings {
                referenced_concepts.insert(b.concept_iri.clone());
            }
        }
    }

    let domain_concepts: Vec<DomainConceptDetail> = referenced_concepts
        .into_iter()
        .filter_map(|c_iri| concepts_by_iri.get(&c_iri).cloned())
        .collect();

    let architectural_invariants = load_architectural_invariants(worktree_root)?;

    Ok(ReconciliationPlanReport {
        active: plan_status.active,
        all_satisfied: plan_status.all_satisfied,
        include_heuristic,
        total_operations: plan_status.total_operations,
        satisfied_count: plan_status.satisfied_count,
        unsatisfied_count: plan_status.unsatisfied_count,
        unsatisfied_operations,
        satisfied_operations,
        intent_specs,
        affected_callers,
        domain_concepts,
        architectural_invariants,
    })
}

pub(crate) fn collect_triples(store: &GrafrStore, kind: GraphKind) -> Result<Vec<Triple>, String> {
    let mut triples = Vec::new();
    store
        .for_each_graph_quad(kind, |q| {
            triples.push(Triple::new(q.subject, q.predicate, q.object));
            Ok(())
        })
        .map_err(|err| err.to_string())?;
    Ok(triples)
}

pub(crate) fn collect_active_plan_target_iris(
    desired_triples: &[Triple],
    snapshot: &GraphNeighborhoodSnapshot,
) -> BTreeSet<String> {
    let p_target = format!("{GR_NAMESPACE}targetEntity");
    let p_realized = format!("{GR_NAMESPACE}realizedBy");
    let p_src = format!("{GR_NAMESPACE}relationSource");
    let p_dst = format!("{GR_NAMESPACE}relationTarget");
    let p_test_target = format!("{GR_NAMESPACE}requiredTestTarget");
    let p_repo_path = format!("{GR_NAMESPACE}repoPath");
    let p_qname = format!("{GR_NAMESPACE}qualifiedName");

    let mut patterns = BTreeSet::new();
    let mut path_by_op: BTreeMap<String, String> = BTreeMap::new();
    let mut qname_by_op: BTreeMap<String, String> = BTreeMap::new();

    for t in desired_triples {
        let p = t.predicate.as_str();
        if (p == p_target || p == p_realized || p == p_src || p == p_dst)
            && let Term::NamedNode(ref o) = t.object
            && o.as_str().starts_with("urn:grafr:entity:")
        {
            patterns.insert(o.as_str().to_string());
        } else if p == p_test_target
            && let Term::Literal(ref lit) = t.object
            && lit.value().starts_with("urn:grafr:entity:")
        {
            patterns.insert(lit.value().to_string());
        } else if let NamedOrBlankNode::NamedNode(ref s) = t.subject {
            if p == p_repo_path
                && let Term::Literal(ref lit) = t.object
            {
                path_by_op.insert(s.as_str().to_string(), normalize_repo_path(lit.value()));
            } else if p == p_qname
                && let Term::Literal(ref lit) = t.object
            {
                qname_by_op.insert(s.as_str().to_string(), lit.value().to_string());
            }
        }
    }

    for (op, rp) in &path_by_op {
        if let Some(qn) = qname_by_op.get(op) {
            patterns.insert(code_entity_iri(rp, qn).as_str().to_string());
        } else {
            patterns.insert(format!("urn:grafr:entity:{rp}"));
        }
    }

    let mut out = BTreeSet::new();
    for ent_iri in snapshot.entities.keys() {
        if patterns
            .iter()
            .any(|pat| matches_iri_or_module_prefix(ent_iri, pat))
        {
            out.insert(ent_iri.clone());
        }
    }
    out
}

pub(crate) fn build_concept_details(
    vocab_triples: &[Triple],
    semantic_triples: &[Triple],
) -> BTreeMap<String, DomainConceptDetail> {
    let skos_concept = format!("{SKOS_NAMESPACE}Concept");
    let p_pref = format!("{SKOS_NAMESPACE}prefLabel");
    let p_alt = format!("{SKOS_NAMESPACE}altLabel");
    let p_broader = format!("{SKOS_NAMESPACE}broader");
    let p_def = format!("{SKOS_NAMESPACE}definition");
    let p_curation = format!("{GR_NAMESPACE}curationState");
    let cls_binding = format!("{GR_NAMESPACE}SemanticBinding");
    let p_subj = format!("{GR_NAMESPACE}subjectEntity");
    let p_bound = format!("{GR_NAMESPACE}boundConcept");

    #[derive(Default)]
    struct RawConcept {
        is_concept: bool,
        pref_label: Option<String>,
        alt_labels: BTreeSet<String>,
        definition: Option<String>,
        broader_iris: BTreeSet<String>,
        curation_state: Option<String>,
    }

    let mut raw_map: BTreeMap<String, RawConcept> = BTreeMap::new();
    for t in vocab_triples {
        let NamedOrBlankNode::NamedNode(ref s) = t.subject else {
            continue;
        };
        let iri = s.as_str().to_string();
        let p = t.predicate.as_str();
        if p == RDF_TYPE_IRI {
            if let Term::NamedNode(ref o) = t.object
                && o.as_str() == skos_concept
            {
                raw_map.entry(iri).or_default().is_concept = true;
            }
        } else if p == p_pref {
            if let Term::Literal(ref lit) = t.object {
                let rec = raw_map.entry(iri).or_default();
                rec.is_concept = true;
                rec.pref_label = Some(lit.value().to_string());
            }
        } else if p == p_alt {
            if let Term::Literal(ref lit) = t.object {
                raw_map
                    .entry(iri)
                    .or_default()
                    .alt_labels
                    .insert(lit.value().to_string());
            }
        } else if p == p_broader {
            if let Term::NamedNode(ref o) = t.object {
                raw_map
                    .entry(iri)
                    .or_default()
                    .broader_iris
                    .insert(o.as_str().to_string());
            }
        } else if p == p_def {
            if let Term::Literal(ref lit) = t.object {
                raw_map.entry(iri).or_default().definition = Some(lit.value().to_string());
            }
        } else if p == p_curation
            && let Term::Literal(ref lit) = t.object
        {
            raw_map.entry(iri).or_default().curation_state = Some(lit.value().to_string());
        }
    }

    let mut binding_iris = BTreeSet::new();
    let mut b_subj: BTreeMap<String, String> = BTreeMap::new();
    let mut b_concept: BTreeMap<String, String> = BTreeMap::new();
    for t in semantic_triples {
        let NamedOrBlankNode::NamedNode(ref s) = t.subject else {
            continue;
        };
        let p = t.predicate.as_str();
        if p == RDF_TYPE_IRI {
            if let Term::NamedNode(ref o) = t.object
                && o.as_str() == cls_binding
            {
                binding_iris.insert(s.as_str().to_string());
            }
        } else if p == p_subj {
            if let Term::NamedNode(ref o) = t.object {
                b_subj.insert(s.as_str().to_string(), o.as_str().to_string());
            }
        } else if p == p_bound
            && let Term::NamedNode(ref o) = t.object
        {
            b_concept.insert(s.as_str().to_string(), o.as_str().to_string());
        }
    }

    let mut bound_by_concept: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for b_iri in binding_iris {
        if let (Some(ent), Some(con)) = (b_subj.get(&b_iri), b_concept.get(&b_iri)) {
            bound_by_concept
                .entry(con.clone())
                .or_default()
                .insert(ent.clone());
        }
    }

    let mut out = BTreeMap::new();
    for (iri, raw) in raw_map {
        if !raw.is_concept {
            continue;
        }
        let fallback_pref = iri.rsplit(':').next().unwrap_or(&iri).to_string();
        let bound_entities: Vec<String> = bound_by_concept
            .remove(&iri)
            .unwrap_or_default()
            .into_iter()
            .collect();
        out.insert(
            iri.clone(),
            DomainConceptDetail {
                concept_iri: iri,
                pref_label: raw.pref_label.unwrap_or(fallback_pref),
                alt_labels: raw.alt_labels.into_iter().collect(),
                definition: raw.definition,
                broader_iris: raw.broader_iris.into_iter().collect(),
                curation_state: raw.curation_state.unwrap_or_else(|| "inferred".to_string()),
                bound_entity_count: bound_entities.len(),
                bound_entities,
            },
        );
    }
    out
}

pub(crate) fn build_bindings_by_entity(
    semantic_triples: &[Triple],
    concepts_by_iri: &BTreeMap<String, DomainConceptDetail>,
) -> BTreeMap<String, Vec<ContextBindingSummary>> {
    let cls_binding = format!("{GR_NAMESPACE}SemanticBinding");
    let p_subj = format!("{GR_NAMESPACE}subjectEntity");
    let p_bound = format!("{GR_NAMESPACE}boundConcept");
    let p_curation = format!("{GR_NAMESPACE}curationState");
    let p_drift = format!("{GR_NAMESPACE}driftState");
    let p_fp = format!("{GR_NAMESPACE}interfaceFingerprint");
    let p_attr = format!("{PROV_NAMESPACE}wasAttributedTo");
    let p_comment = format!("{RDFS_NAMESPACE}comment");

    #[derive(Default)]
    struct RawBind {
        is_binding: bool,
        subject: Option<String>,
        concept: Option<String>,
        curation: Option<String>,
        drift: Option<String>,
        fp: Option<String>,
        attributed_to: Option<String>,
        rationale: Option<String>,
    }

    let mut raw_map: BTreeMap<String, RawBind> = BTreeMap::new();
    for t in semantic_triples {
        let NamedOrBlankNode::NamedNode(ref s) = t.subject else {
            continue;
        };
        let b_iri = s.as_str().to_string();
        let p = t.predicate.as_str();
        if p == RDF_TYPE_IRI {
            if let Term::NamedNode(ref o) = t.object
                && o.as_str() == cls_binding
            {
                raw_map.entry(b_iri).or_default().is_binding = true;
            }
        } else if p == p_subj {
            if let Term::NamedNode(ref o) = t.object {
                raw_map.entry(b_iri).or_default().subject = Some(o.as_str().to_string());
            }
        } else if p == p_bound {
            if let Term::NamedNode(ref o) = t.object {
                raw_map.entry(b_iri).or_default().concept = Some(o.as_str().to_string());
            }
        } else if p == p_curation {
            if let Term::Literal(ref lit) = t.object {
                raw_map.entry(b_iri).or_default().curation = Some(lit.value().to_string());
            }
        } else if p == p_drift {
            if let Term::Literal(ref lit) = t.object {
                raw_map.entry(b_iri).or_default().drift = Some(lit.value().to_string());
            }
        } else if p == p_fp {
            if let Term::Literal(ref lit) = t.object {
                raw_map.entry(b_iri).or_default().fp = Some(lit.value().to_string());
            }
        } else if p == p_attr {
            if let Term::NamedNode(ref o) = t.object {
                raw_map.entry(b_iri).or_default().attributed_to = Some(o.as_str().to_string());
            }
        } else if p == p_comment
            && let Term::Literal(ref lit) = t.object
        {
            let text = lit.value().trim();
            if !text.is_empty() {
                raw_map.entry(b_iri).or_default().rationale = Some(text.to_string());
            }
        }
    }

    let mut by_entity: BTreeMap<String, Vec<ContextBindingSummary>> = BTreeMap::new();
    for (b_iri, raw) in raw_map {
        if !raw.is_binding {
            continue;
        }
        let (Some(subj), Some(con)) = (raw.subject, raw.concept) else {
            continue;
        };
        let pref = concepts_by_iri.get(&con).map(|c| c.pref_label.clone());
        by_entity
            .entry(subj)
            .or_default()
            .push(ContextBindingSummary {
                binding_iri: b_iri,
                concept_iri: con,
                concept_pref_label: pref,
                curation_state: raw.curation.unwrap_or_else(|| "inferred".to_string()),
                drift_state: raw.drift.unwrap_or_else(|| "verified".to_string()),
                interface_fingerprint: raw.fp.unwrap_or_default(),
                attributed_to: raw.attributed_to,
                rationale: raw.rationale,
            });
    }
    by_entity
}

#[derive(Default)]
pub(crate) struct RawActualEntity {
    pub entity_iri: String,
    pub is_code_entity: bool,
    pub is_test_entity: bool,
    pub entity_kind: String,
    pub types: BTreeSet<String>,
    pub repo_path: String,
    pub qualified_name: String,
    pub language: String,
    pub visibility: String,
    pub signature: String,
    pub interface_fingerprint: String,
    pub doc_summary: Option<String>,
    pub start_line: Option<u32>,
    pub end_line: Option<u32>,
    pub roles: BTreeSet<String>,
    pub contract_keys: BTreeSet<String>,
    pub enclosing_module: Option<String>,
}

impl RawActualEntity {
    pub(crate) fn to_summary(
        &self,
        semantic_bindings: Vec<ContextBindingSummary>,
    ) -> ContextEntitySummary {
        ContextEntitySummary {
            entity_iri: self.entity_iri.clone(),
            entity_kind: self.entity_kind.clone(),
            repo_path: self.repo_path.clone(),
            qualified_name: self.qualified_name.clone(),
            language: self.language.clone(),
            visibility: self.visibility.clone(),
            signature: self.signature.clone(),
            interface_fingerprint: self.interface_fingerprint.clone(),
            doc_summary: self.doc_summary.clone(),
            start_line: self.start_line,
            end_line: self.end_line,
            architectural_roles: self.roles.iter().cloned().collect(),
            contract_keys: self.contract_keys.iter().cloned().collect(),
            semantic_bindings,
        }
    }
}

pub(crate) struct GraphNeighborhoodSnapshot {
    pub entities: BTreeMap<String, RawActualEntity>,
    pub external_symbols: BTreeMap<String, ContextExternalSymbolSummary>,
    pub module_defines: BTreeMap<String, BTreeSet<String>>,
    pub relations: BTreeSet<ContextRelationSummary>,
    pub contract_links: BTreeSet<ContextContractLink>,
    pub directional_edges: BTreeSet<ContextRelationSummary>,
    pub verifies_targets: BTreeMap<String, BTreeSet<String>>,
    pub adjacency: BTreeMap<String, BTreeSet<String>>,
    pub inbound_edges: BTreeMap<String, Vec<(String, String)>>,
}

impl GraphNeighborhoodSnapshot {
    pub(crate) fn build(actual_triples: &[Triple], include_heuristic: bool) -> Self {
        let cls_code_entity = format!("{GR_NAMESPACE}CodeEntity");
        let cls_module = format!("{GR_NAMESPACE}Module");
        let cls_type = format!("{GR_NAMESPACE}TypeDefinition");
        let cls_callable = format!("{GR_NAMESPACE}Callable");
        let cls_endpoint = format!("{GR_NAMESPACE}Endpoint");
        let cls_datastore = format!("{GR_NAMESPACE}DataStore");
        let cls_ext_sym = format!("{GR_NAMESPACE}ExternalSymbol");
        let cls_struct_rel = format!("{GR_NAMESPACE}StructuralRelation");

        let p_defines = format!("{GR_NAMESPACE}defines");
        let p_repo_path = format!("{GR_NAMESPACE}repoPath");
        let p_qname = format!("{GR_NAMESPACE}qualifiedName");
        let p_lang = format!("{GR_NAMESPACE}language");
        let p_vis = format!("{GR_NAMESPACE}visibility");
        let p_sig = format!("{GR_NAMESPACE}signature");
        let p_doc_summary = format!("{GR_NAMESPACE}docSummary");
        let p_start_line = format!("{GR_NAMESPACE}startLine");
        let p_end_line = format!("{GR_NAMESPACE}endLine");
        let p_fp = format!("{GR_NAMESPACE}interfaceFingerprint");
        let p_role = format!("{GR_NAMESPACE}hasRole");
        let p_contract = format!("{GR_NAMESPACE}contractKey");
        let p_is_test = format!("{GR_NAMESPACE}isTestEntity");
        let p_eco = format!("{GR_NAMESPACE}ecosystem");
        let p_pkg = format!("{GR_NAMESPACE}packageName");
        let p_rel_src = format!("{GR_NAMESPACE}relationSource");
        let p_rel_dst = format!("{GR_NAMESPACE}relationTarget");
        let p_rel_kind = format!("{GR_NAMESPACE}relationKind");
        let p_res_conf = format!("{GR_NAMESPACE}resolutionConfidence");
        let p_comm_via = format!("{GR_NAMESPACE}communicatesVia");
        let p_verifies = format!("{GR_NAMESPACE}verifies");

        let direct_flow_preds: [(&str, &str); 7] = [
            ("callsEndpoint", "callsEndpoint"),
            ("readsFrom", "readsFrom"),
            ("writesTo", "writesTo"),
            ("publishesTo", "publishesTo"),
            ("subscribesTo", "subscribesTo"),
            ("implements", "implements"),
            ("extends", "extends"),
        ];

        let mut reified_iris = BTreeSet::new();
        let mut ext_iris = BTreeSet::new();
        for t in actual_triples {
            if t.predicate.as_str() == RDF_TYPE_IRI
                && let (NamedOrBlankNode::NamedNode(s), Term::NamedNode(o)) =
                    (&t.subject, &t.object)
            {
                if o.as_str() == cls_struct_rel {
                    reified_iris.insert(s.as_str().to_string());
                } else if o.as_str() == cls_ext_sym {
                    ext_iris.insert(s.as_str().to_string());
                }
            }
        }

        #[derive(Default)]
        struct RawRel {
            src: Option<String>,
            dst: Option<String>,
            kind: Option<String>,
            conf: Option<String>,
        }
        #[derive(Default)]
        struct RawExt {
            ecosystem: String,
            package_name: String,
            qualified_name: Option<String>,
        }

        let mut entities: BTreeMap<String, RawActualEntity> = BTreeMap::new();
        let mut raw_exts: BTreeMap<String, RawExt> = BTreeMap::new();
        let mut raw_rels: BTreeMap<String, RawRel> = BTreeMap::new();
        let mut module_defines: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut child_to_module: BTreeMap<String, String> = BTreeMap::new();
        let mut raw_comm_pairs: BTreeSet<(String, String)> = BTreeSet::new();
        let mut raw_direct_flow: BTreeSet<(String, &'static str, String)> = BTreeSet::new();
        let mut verifies_targets: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

        for t in actual_triples {
            let NamedOrBlankNode::NamedNode(ref s) = t.subject else {
                continue;
            };
            let subj = s.as_str().to_string();
            let p = t.predicate.as_str();

            if reified_iris.contains(&subj) {
                let r = raw_rels.entry(subj).or_default();
                if p == p_rel_src {
                    if let Term::NamedNode(ref o) = t.object {
                        r.src = Some(o.as_str().to_string());
                    }
                } else if p == p_rel_dst {
                    if let Term::NamedNode(ref o) = t.object {
                        r.dst = Some(o.as_str().to_string());
                    }
                } else if p == p_rel_kind {
                    if let Term::Literal(ref lit) = t.object {
                        r.kind = Some(lit.value().to_string());
                    }
                } else if p == p_res_conf
                    && let Term::Literal(ref lit) = t.object
                {
                    r.conf = Some(lit.value().to_string());
                }
                continue;
            }

            if ext_iris.contains(&subj) {
                let ext = raw_exts.entry(subj).or_default();
                if p == p_eco {
                    if let Term::Literal(ref lit) = t.object {
                        ext.ecosystem = lit.value().to_string();
                    }
                } else if p == p_pkg {
                    if let Term::Literal(ref lit) = t.object {
                        ext.package_name = lit.value().to_string();
                    }
                } else if p == p_qname
                    && let Term::Literal(ref lit) = t.object
                {
                    ext.qualified_name = Some(lit.value().to_string());
                }
                continue;
            }

            if p == p_defines {
                if let Term::NamedNode(ref o) = t.object {
                    let obj_str = o.as_str().to_string();
                    module_defines
                        .entry(subj.clone())
                        .or_default()
                        .insert(obj_str.clone());
                    child_to_module.insert(obj_str, subj);
                }
                continue;
            }
            if p == p_comm_via {
                if let Term::NamedNode(ref o) = t.object {
                    raw_comm_pairs.insert((subj, o.as_str().to_string()));
                }
                continue;
            }
            if p == p_verifies {
                if let Term::NamedNode(ref o) = t.object {
                    verifies_targets
                        .entry(o.as_str().to_string())
                        .or_default()
                        .insert(subj);
                }
                continue;
            }
            if let Some(local) = p.strip_prefix(GR_NAMESPACE)
                && let Some((_, canonical_kind)) =
                    direct_flow_preds.iter().find(|(k, _)| *k == local)
                && let Term::NamedNode(ref o) = t.object
            {
                raw_direct_flow.insert((subj, *canonical_kind, o.as_str().to_string()));
                continue;
            }

            let ent = entities
                .entry(subj.clone())
                .or_insert_with(|| RawActualEntity {
                    entity_iri: subj,
                    ..RawActualEntity::default()
                });

            if p == RDF_TYPE_IRI {
                if let Term::NamedNode(ref o) = t.object {
                    if o.as_str() == cls_code_entity {
                        ent.is_code_entity = true;
                    }
                    ent.types.insert(o.as_str().to_string());
                }
            } else if p == p_repo_path {
                if let Term::Literal(ref lit) = t.object {
                    ent.repo_path = normalize_repo_path(lit.value());
                }
            } else if p == p_qname {
                if let Term::Literal(ref lit) = t.object {
                    ent.qualified_name = lit.value().to_string();
                }
            } else if p == p_lang {
                if let Term::Literal(ref lit) = t.object {
                    ent.language = lit.value().to_string();
                }
            } else if p == p_vis {
                if let Term::Literal(ref lit) = t.object {
                    ent.visibility = lit.value().to_string();
                }
            } else if p == p_sig {
                if let Term::Literal(ref lit) = t.object {
                    ent.signature = lit.value().to_string();
                }
            } else if p == p_doc_summary {
                if let Term::Literal(ref lit) = t.object {
                    let text = lit.value().trim();
                    if !text.is_empty() {
                        ent.doc_summary = Some(text.to_string());
                    }
                }
            } else if p == p_start_line {
                if let Term::Literal(ref lit) = t.object {
                    ent.start_line = lit.value().parse::<u32>().ok();
                }
            } else if p == p_end_line {
                if let Term::Literal(ref lit) = t.object {
                    ent.end_line = lit.value().parse::<u32>().ok();
                }
            } else if p == p_fp {
                if let Term::Literal(ref lit) = t.object {
                    ent.interface_fingerprint = lit.value().to_string();
                }
            } else if p == p_is_test {
                if let Term::Literal(ref lit) = t.object
                    && lit.value().trim().eq_ignore_ascii_case("true")
                {
                    ent.is_test_entity = true;
                }
            } else if p == p_role {
                if let Term::NamedNode(ref o) = t.object {
                    let role_label = o
                        .as_str()
                        .strip_prefix(GR_NAMESPACE)
                        .unwrap_or(o.as_str())
                        .to_string();
                    ent.roles.insert(role_label);
                }
            } else if p == p_contract
                && let Term::Literal(ref lit) = t.object
            {
                ent.contract_keys.insert(lit.value().to_string());
            }
        }

        entities.retain(|_, e| e.is_code_entity || !e.types.is_empty());
        for (iri, ent) in &mut entities {
            ent.entity_kind = if ent.types.contains(&cls_endpoint) {
                "Endpoint"
            } else if ent.types.contains(&cls_callable) {
                "Callable"
            } else if ent.types.contains(&cls_type) {
                "TypeDefinition"
            } else if ent.types.contains(&cls_datastore) {
                "DataStore"
            } else if ent.types.contains(&cls_module) {
                "Module"
            } else {
                "CodeEntity"
            }
            .to_string();
            if ent.entity_kind != "Module" {
                ent.enclosing_module = child_to_module
                    .get(iri)
                    .cloned()
                    .or_else(|| iri.split_once('#').map(|(m, _)| m.to_string()));
            }
        }

        let mut external_symbols = BTreeMap::new();
        for iri in ext_iris {
            let raw = raw_exts.remove(&iri).unwrap_or_default();
            external_symbols.insert(
                iri.clone(),
                ContextExternalSymbolSummary {
                    symbol_iri: iri,
                    ecosystem: raw.ecosystem,
                    package_name: raw.package_name,
                    qualified_name: raw.qualified_name,
                },
            );
        }

        let mut relations = BTreeSet::new();
        let mut directional_edges = BTreeSet::new();
        let mut adjacency: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut inbound_edges: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();

        for r in raw_rels.into_values() {
            let (Some(src), Some(dst)) = (r.src, r.dst) else {
                continue;
            };
            let conf = r.conf.unwrap_or_else(|| "resolved".to_string());
            if conf.eq_ignore_ascii_case("heuristic") && !include_heuristic {
                continue;
            }
            let kind = r.kind.unwrap_or_else(|| "dependsOn".to_string());
            if kind.eq_ignore_ascii_case("verifies") {
                verifies_targets
                    .entry(dst.clone())
                    .or_default()
                    .insert(src.clone());
            }

            adjacency
                .entry(src.clone())
                .or_default()
                .insert(dst.clone());
            adjacency
                .entry(dst.clone())
                .or_default()
                .insert(src.clone());
            inbound_edges
                .entry(dst.clone())
                .or_default()
                .push((src.clone(), kind.clone()));
            let summary = ContextRelationSummary {
                source_iri: src,
                target_iri: dst,
                relation_kind: kind.clone(),
                resolution_confidence: conf,
            };
            if !kind.eq_ignore_ascii_case("defines") && !kind.eq_ignore_ascii_case("verifies") {
                directional_edges.insert(summary.clone());
            }
            relations.insert(summary);
        }

        for (src, kind, dst) in raw_direct_flow {
            let is_heuristic_pair = relations.iter().any(|r| {
                r.source_iri == src
                    && r.target_iri == dst
                    && r.relation_kind == kind
                    && r.resolution_confidence.eq_ignore_ascii_case("heuristic")
            });
            if is_heuristic_pair && !include_heuristic {
                continue;
            }
            let summary = ContextRelationSummary {
                source_iri: src.clone(),
                target_iri: dst.clone(),
                relation_kind: kind.to_string(),
                resolution_confidence: "resolved".to_string(),
            };
            adjacency
                .entry(src.clone())
                .or_default()
                .insert(dst.clone());
            adjacency
                .entry(dst.clone())
                .or_default()
                .insert(src.clone());
            directional_edges.insert(summary);
        }

        let mut contract_links = BTreeSet::new();
        for (src, dst) in raw_comm_pairs {
            let src_keys = entities
                .get(&src)
                .map(|e| &e.contract_keys)
                .cloned()
                .unwrap_or_default();
            let dst_keys = entities
                .get(&dst)
                .map(|e| &e.contract_keys)
                .cloned()
                .unwrap_or_default();
            let shared: Vec<String> = src_keys.intersection(&dst_keys).cloned().collect();

            adjacency
                .entry(src.clone())
                .or_default()
                .insert(dst.clone());
            adjacency
                .entry(dst.clone())
                .or_default()
                .insert(src.clone());
            inbound_edges
                .entry(dst.clone())
                .or_default()
                .push((src.clone(), "communicatesVia".to_string()));

            contract_links.insert(ContextContractLink {
                source_iri: src,
                target_iri: dst,
                shared_contract_keys: shared,
            });
        }

        Self {
            entities,
            external_symbols,
            module_defines,
            relations,
            contract_links,
            directional_edges,
            verifies_targets,
            adjacency,
            inbound_edges,
        }
    }

    pub(crate) fn collect_inbound_callers(
        &self,
        target_entities: &BTreeSet<String>,
    ) -> Vec<AffectedCallerSummary> {
        let mut out = BTreeSet::new();
        for dst in target_entities {
            let Some(incoming) = self.inbound_edges.get(dst) else {
                continue;
            };
            for (caller_iri, rel_kind) in incoming {
                if caller_iri == dst {
                    continue;
                }
                if let Some(ent) = self.entities.get(caller_iri) {
                    out.insert(AffectedCallerSummary {
                        entity_iri: ent.entity_iri.clone(),
                        entity_kind: ent.entity_kind.clone(),
                        repo_path: ent.repo_path.clone(),
                        qualified_name: ent.qualified_name.clone(),
                        signature: ent.signature.clone(),
                        relation_kind: rel_kind.clone(),
                        target_iri: dst.clone(),
                    });
                }
            }
        }
        out.into_iter().collect()
    }
}

pub(crate) fn matches_iri_or_module_prefix(actual_iri: &str, pattern_iri: &str) -> bool {
    if actual_iri == pattern_iri {
        return true;
    }
    if pattern_iri.contains('#') {
        return false;
    }
    actual_iri.starts_with(&format!("{pattern_iri}/"))
        || actual_iri.starts_with(&format!("{pattern_iri}#"))
}

pub fn collect_all_shape_files(
    shapes_dir: &Path,
) -> Result<Vec<std::path::PathBuf>, std::io::Error> {
    let mut files = Vec::new();
    if !shapes_dir.is_dir() {
        return Ok(files);
    }
    collect_ttl_recursive(shapes_dir, &mut files)?;
    files.sort();
    Ok(files)
}

fn collect_ttl_recursive(
    dir: &Path,
    out: &mut Vec<std::path::PathBuf>,
) -> Result<(), std::io::Error> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            collect_ttl_recursive(&path, out)?;
        } else if path.extension().and_then(|s| s.to_str()) == Some("ttl") {
            out.push(path);
        }
    }
    Ok(())
}

pub(crate) fn load_architectural_invariants(
    worktree_root: &Path,
) -> Result<Vec<ArchitecturalInvariantSummary>, String> {
    let shapes_dir = worktree_root.join(".grafr/shapes");
    let files = collect_all_shape_files(&shapes_dir).map_err(|e| e.to_string())?;

    let cls_node_shape = format!("{SHACL_NAMESPACE}NodeShape");
    let p_target_cls = format!("{SHACL_NAMESPACE}targetClass");
    let p_sparql = format!("{SHACL_NAMESPACE}sparql");
    let p_property = format!("{SHACL_NAMESPACE}property");
    let p_message = format!("{SHACL_NAMESPACE}message");

    let mut out = Vec::new();
    for path in files {
        let rel = path
            .strip_prefix(worktree_root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        let raw = fs::read_to_string(&path).map_err(|e| e.to_string())?;
        let triples = parse_canonical_turtle(&raw, &rel).map_err(|e| e.to_string())?;

        let mut node_shapes = BTreeSet::new();
        let mut target_classes_by_shape: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut constraints_by_shape: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut messages_by_subject: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

        for t in &triples {
            let NamedOrBlankNode::NamedNode(ref s) = t.subject else {
                continue;
            };
            let subj = s.as_str().to_string();
            let p = t.predicate.as_str();
            if p == RDF_TYPE_IRI {
                if let Term::NamedNode(ref o) = t.object
                    && o.as_str() == cls_node_shape
                {
                    node_shapes.insert(subj);
                }
            } else if p == p_target_cls {
                if let Term::NamedNode(ref o) = t.object {
                    target_classes_by_shape
                        .entry(subj)
                        .or_default()
                        .insert(o.as_str().to_string());
                }
            } else if p == p_sparql || p == p_property {
                if let Term::NamedNode(ref o) = t.object {
                    constraints_by_shape
                        .entry(subj)
                        .or_default()
                        .insert(o.as_str().to_string());
                }
            } else if p == p_message
                && let Term::Literal(ref lit) = t.object
            {
                messages_by_subject
                    .entry(subj)
                    .or_default()
                    .insert(lit.value().to_string());
            }
        }

        for shape_iri in node_shapes {
            let mut msgs = messages_by_subject
                .get(&shape_iri)
                .cloned()
                .unwrap_or_default();
            if let Some(constraints) = constraints_by_shape.get(&shape_iri) {
                for c_iri in constraints {
                    if let Some(c_msgs) = messages_by_subject.get(c_iri) {
                        msgs.extend(c_msgs.iter().cloned());
                    }
                }
            }
            out.push(ArchitecturalInvariantSummary {
                relative_file: rel.clone(),
                target_classes: target_classes_by_shape
                    .remove(&shape_iri)
                    .unwrap_or_default()
                    .into_iter()
                    .collect(),
                messages: msgs.into_iter().collect(),
                shape_iri,
            });
        }
    }
    Ok(out)
}
