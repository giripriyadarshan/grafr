//! Reusable read-only architectural analysis helpers (`search_architecture`,
//! `analyze_impact`, `trace_flow`, and `get_architecture_diff`) shared across
//! `grafr-mcp` and `grafr-server`.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;

use grafr_core::iri::{GraphKind, code_entity_iri, domain_concept_iri, normalize_repo_path};
use grafr_core::store::GrafrStore;
use grafr_semantic::extract_head_baseline_snapshot;
use grafr_verify::governance::{collect_working_tree_changed_paths, evaluate_governance_integrity};
use grafr_verify::plan::{
    PlanEvalContext, evaluate_change_plan_with_context, extract_scope_fences_from_triples,
    summarize_edge_confidence,
};
use grafr_verify::report::{EdgeConfidenceSummary, GovernanceViolationKind};
use oxrdf::Triple;
use serde::{Deserialize, Serialize};

use crate::context::{
    ArchitecturalInvariantSummary, ContextBindingSummary, DomainConceptDetail,
    GraphNeighborhoodSnapshot, RawActualEntity, build_bindings_by_entity, build_concept_details,
    collect_triples, load_architectural_invariants,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchitectureSearchMatch {
    pub id: String,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entity_kind: Option<String>,
    pub display_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rationales: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contract_keys: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_concept_iri: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_concept_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_module_iri: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_module_label: Option<String>,
    pub verifies_test_count: usize,
    pub match_reason: String,
    pub score: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchitectureSearchReport {
    pub query: String,
    pub scope: String,
    pub include_tests: bool,
    pub total_matches: usize,
    pub results: Vec<ArchitectureSearchMatch>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImpactEntitySummary {
    pub entity_iri: String,
    pub entity_kind: String,
    pub qualified_name: String,
    pub repo_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contract_keys: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImpactCapabilitySummary {
    pub concept_iri: String,
    pub pref_label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub definition: Option<String>,
    pub affected_entity_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImpactModuleSummary {
    pub module_iri: String,
    pub repo_path: String,
    pub affected_entity_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImpactAnalysisReport {
    pub target_iri: String,
    pub target_kind: String,
    pub depth: usize,
    pub include_heuristic: bool,
    pub risk_level: String,
    pub direct_caller_count: usize,
    pub transitive_caller_count: usize,
    pub direct_callers: Vec<ImpactEntitySummary>,
    pub affected_capabilities: Vec<ImpactCapabilitySummary>,
    pub affected_endpoints: Vec<ImpactEntitySummary>,
    pub affected_modules: Vec<ImpactModuleSummary>,
    pub applicable_invariants: Vec<ArchitecturalInvariantSummary>,
    pub edge_confidence_summary: EdgeConfidenceSummary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowTraceNode {
    pub node_iri: String,
    pub node_kind: String,
    pub qualified_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contract_keys: Vec<String>,
    pub step_distance: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct FlowTraceEdge {
    pub source_iri: String,
    pub target_iri: String,
    pub relation_kind: String,
    pub resolution_confidence: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contract_keys: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowTraceStep {
    pub step_distance: i32,
    pub from_iri: String,
    pub to_iri: String,
    pub relation_kind: String,
    pub resolution_confidence: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contract_keys: Vec<String>,
    pub node_iri: String,
    pub node_kind: String,
    pub qualified_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc_summary: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceFlowReport {
    pub target_iri: String,
    pub target_kind: String,
    pub direction: String,
    pub depth: usize,
    pub include_heuristic: bool,
    pub seed_entities: Vec<String>,
    pub upstream_steps: Vec<FlowTraceStep>,
    pub downstream_steps: Vec<FlowTraceStep>,
    pub nodes: Vec<FlowTraceNode>,
    pub edges: Vec<FlowTraceEdge>,
    pub edge_confidence_summary: EdgeConfidenceSummary,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct DiffEntitySummary {
    pub entity_iri: String,
    pub entity_kind: String,
    pub repo_path: String,
    pub qualified_name: String,
    pub visibility: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub interface_fingerprint: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct InterfaceChangedEntitySummary {
    pub entity_iri: String,
    pub entity_kind: String,
    pub repo_path: String,
    pub qualified_name: String,
    pub old_fingerprint: String,
    pub new_fingerprint: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct DiffEdgeSummary {
    pub source_iri: String,
    pub target_iri: String,
    pub relation_kind: String,
    pub resolution_confidence: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contract_keys: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct DriftedBindingSummary {
    pub binding_iri: String,
    pub subject_entity_iri: String,
    pub concept_iri: String,
    pub curation_state: String,
    pub previous_drift_state: String,
    pub current_drift_state: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ArchitectureDiffSummary {
    pub added_entity_count: usize,
    pub removed_entity_count: usize,
    pub interface_changed_count: usize,
    pub added_edge_count: usize,
    pub removed_edge_count: usize,
    pub out_of_scope_count: usize,
    pub undocumented_public_count: usize,
    pub newly_drifted_binding_count: usize,
    pub affected_capability_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchitectureDiffReport {
    pub baseline: String,
    pub include_heuristic: bool,
    pub has_head_commit: bool,
    pub added_entities: Vec<DiffEntitySummary>,
    pub removed_entities: Vec<DiffEntitySummary>,
    pub interface_changed_entities: Vec<InterfaceChangedEntitySummary>,
    pub added_edges: Vec<DiffEdgeSummary>,
    pub removed_edges: Vec<DiffEdgeSummary>,
    pub out_of_scope_paths: Vec<String>,
    pub undocumented_public_entities: Vec<DiffEntitySummary>,
    pub newly_drifted_bindings: Vec<DriftedBindingSummary>,
    pub affected_capabilities: Vec<String>,
    pub summary: ArchitectureDiffSummary,
}

pub fn search_architecture_in_store(
    store: &GrafrStore,
    query: &str,
    scope: Option<&str>,
    limit: Option<usize>,
    include_tests: bool,
) -> Result<ArchitectureSearchReport, String> {
    let normalized_scope = match scope.map(str::trim).filter(|s| !s.is_empty()) {
        None => "all",
        Some(s) if s.eq_ignore_ascii_case("all") => "all",
        Some(s) if s.eq_ignore_ascii_case("concept") => "concept",
        Some(s) if s.eq_ignore_ascii_case("module") => "module",
        Some(s) if s.eq_ignore_ascii_case("symbol") => "symbol",
        Some(s) if s.eq_ignore_ascii_case("contract") => "contract",
        Some(other) => {
            return Err(format!(
                "invalid search scope '{other}'; expected \"all\", \"concept\", \"module\", \"symbol\", or \"contract\""
            ));
        }
    };
    let max_results = limit.unwrap_or(20).clamp(1, 100);
    let trimmed_query = query.trim();
    if trimmed_query.is_empty() {
        return Ok(ArchitectureSearchReport {
            query: String::new(),
            scope: normalized_scope.to_string(),
            include_tests,
            total_matches: 0,
            results: Vec::new(),
        });
    }

    let vocab_triples = collect_triples(store, GraphKind::Vocabulary)?;
    let semantic_triples = collect_triples(store, GraphKind::Semantic)?;
    let actual_triples = collect_triples(store, GraphKind::Actual)?;

    let concepts_by_iri = build_concept_details(&vocab_triples, &semantic_triples);
    let bindings_by_entity = build_bindings_by_entity(&semantic_triples, &concepts_by_iri);
    let snapshot = GraphNeighborhoodSnapshot::build(&actual_triples, false);

    let full_lower = trimmed_query.to_ascii_lowercase();
    let tokens = tokenize_search_query(trimmed_query);
    if tokens.is_empty() {
        return Ok(ArchitectureSearchReport {
            query: trimmed_query.to_string(),
            scope: normalized_scope.to_string(),
            include_tests,
            total_matches: 0,
            results: Vec::new(),
        });
    }

    let mut ranked: Vec<(u32, ArchitectureSearchMatch)> = Vec::new();

    if matches!(normalized_scope, "all" | "concept") {
        for (c_iri, concept) in &concepts_by_iri {
            let alt_refs: Vec<&str> = concept.alt_labels.iter().map(String::as_str).collect();
            let mut rich = Vec::new();
            if let Some(ref def) = concept.definition {
                rich.push(def.as_str());
            }
            let exact = [concept.pref_label.as_str(), c_iri.as_str()];
            let primary = [concept.pref_label.as_str(), c_iri.as_str()];

            if let Some((score, reason)) = score_search_fields(
                &full_lower,
                &tokens,
                &exact,
                &primary,
                &alt_refs,
                &[],
                None,
                &rich,
                &[],
            ) {
                let parent_concept = concept
                    .broader_iris
                    .iter()
                    .find(|b| concepts_by_iri.contains_key(*b))
                    .and_then(|b| {
                        concepts_by_iri
                            .get(b)
                            .map(|pc| (b.clone(), pc.pref_label.clone()))
                    });
                let mut distinct_tests = BTreeSet::new();
                for ent_iri in &concept.bound_entities {
                    if let Some(tests) = snapshot.verifies_targets.get(ent_iri) {
                        distinct_tests.extend(tests.iter().cloned());
                    }
                }
                ranked.push((
                    score,
                    ArchitectureSearchMatch {
                        id: c_iri.clone(),
                        kind: "domain_concept".to_string(),
                        entity_kind: None,
                        display_name: concept.pref_label.clone(),
                        repo_path: None,
                        summary: concept.definition.clone(),
                        rationales: Vec::new(),
                        contract_keys: Vec::new(),
                        parent_concept_iri: parent_concept.as_ref().map(|(i, _)| i.clone()),
                        parent_concept_label: parent_concept.map(|(_, l)| l),
                        parent_module_iri: None,
                        parent_module_label: None,
                        verifies_test_count: distinct_tests.len(),
                        match_reason: reason.to_string(),
                        score,
                    },
                ));
            }
        }
    }

    if matches!(normalized_scope, "all" | "module" | "symbol" | "contract") {
        for (ent_iri, ent) in &snapshot.entities {
            let is_module = ent.entity_kind == "Module";
            if normalized_scope == "module" && !is_module {
                continue;
            }
            if normalized_scope == "symbol" && is_module {
                continue;
            }
            if normalized_scope == "contract" && ent.contract_keys.is_empty() {
                continue;
            }
            if !include_tests && is_test_entity_record(ent, &snapshot) {
                continue;
            }

            let bindings = bindings_by_entity.get(ent_iri);
            let mut rationales: Vec<String> = Vec::new();
            if let Some(list) = bindings {
                for b in list {
                    if let Some(ref rat) = b.rationale
                        && !rat.trim().is_empty()
                        && !rationales.contains(rat)
                    {
                        rationales.push(rat.clone());
                    }
                }
            }
            let parent_concept = primary_concept_hint(
                ent_iri,
                ent.enclosing_module.as_deref(),
                &bindings_by_entity,
                &concepts_by_iri,
            );
            let mut concept_terms: Vec<&str> = Vec::new();
            if let Some((_, ref label)) = parent_concept {
                concept_terms.push(label.as_str());
            }

            let label = if is_module {
                ent.repo_path.as_str()
            } else {
                ent.qualified_name.as_str()
            };
            let exact = [label, ent_iri.as_str()];
            let primary = [label, ent_iri.as_str()];
            let contract_refs: Vec<&str> = ent.contract_keys.iter().map(String::as_str).collect();
            let mut rich: Vec<&str> = Vec::new();
            if let Some(ref doc) = ent.doc_summary {
                rich.push(doc.as_str());
            }
            for r in &rationales {
                rich.push(r.as_str());
            }

            if let Some((score, reason)) = score_search_fields(
                &full_lower,
                &tokens,
                &exact,
                &primary,
                &concept_terms,
                &contract_refs,
                Some(&ent.repo_path),
                &rich,
                &[],
            ) {
                let mut distinct_tests = BTreeSet::new();
                if let Some(tests) = snapshot.verifies_targets.get(ent_iri) {
                    distinct_tests.extend(tests.iter().cloned());
                }
                if is_module && let Some(children) = snapshot.module_defines.get(ent_iri) {
                    for child in children {
                        if let Some(tests) = snapshot.verifies_targets.get(child) {
                            distinct_tests.extend(tests.iter().cloned());
                        }
                    }
                }

                let (parent_mod_iri, parent_mod_label) = if !is_module {
                    match ent.enclosing_module.as_ref() {
                        Some(m_iri) => {
                            let m_label = snapshot
                                .entities
                                .get(m_iri)
                                .map(|m| m.repo_path.clone())
                                .unwrap_or_else(|| m_iri.clone());
                            (Some(m_iri.clone()), Some(m_label))
                        }
                        None => (None, None),
                    }
                } else {
                    (None, None)
                };

                let kind_slug = entity_kind_slug(&ent.entity_kind);
                ranked.push((
                    score,
                    ArchitectureSearchMatch {
                        id: ent_iri.clone(),
                        kind: kind_slug.to_string(),
                        entity_kind: Some(ent.entity_kind.clone()),
                        display_name: label.to_string(),
                        repo_path: Some(ent.repo_path.clone()),
                        summary: ent
                            .doc_summary
                            .clone()
                            .or_else(|| rationales.first().cloned()),
                        rationales,
                        contract_keys: ent.contract_keys.iter().cloned().collect(),
                        parent_concept_iri: parent_concept.as_ref().map(|(i, _)| i.clone()),
                        parent_concept_label: parent_concept.map(|(_, l)| l),
                        parent_module_iri: parent_mod_iri,
                        parent_module_label: parent_mod_label,
                        verifies_test_count: distinct_tests.len(),
                        match_reason: reason.to_string(),
                        score,
                    },
                ));
            }
        }
    }

    ranked.sort_by(|(sa, a), (sb, b)| {
        sb.cmp(sa)
            .then_with(|| a.display_name.cmp(&b.display_name))
            .then_with(|| a.id.cmp(&b.id))
    });

    let total_matches = ranked.len();
    let results: Vec<ArchitectureSearchMatch> = ranked
        .into_iter()
        .take(max_results)
        .map(|(_, item)| item)
        .collect();

    Ok(ArchitectureSearchReport {
        query: trimmed_query.to_string(),
        scope: normalized_scope.to_string(),
        include_tests,
        total_matches,
        results,
    })
}

pub fn analyze_impact_in_store(
    worktree_root: &Path,
    store: &GrafrStore,
    raw_target: &str,
    depth: Option<usize>,
    include_heuristic: bool,
) -> Result<ImpactAnalysisReport, String> {
    let trimmed = raw_target.trim();
    if trimmed.is_empty() {
        return Err("`target` must not be empty".to_string());
    }
    let max_depth = depth.unwrap_or(3).clamp(1, 4);

    let vocab_triples = collect_triples(store, GraphKind::Vocabulary)?;
    let semantic_triples = collect_triples(store, GraphKind::Semantic)?;
    let actual_triples = collect_triples(store, GraphKind::Actual)?;

    let concepts_by_iri = build_concept_details(&vocab_triples, &semantic_triples);
    let bindings_by_entity = build_bindings_by_entity(&semantic_triples, &concepts_by_iri);
    let snapshot = GraphNeighborhoodSnapshot::build(&actual_triples, include_heuristic);

    let resolved = resolve_analysis_target(&snapshot, &concepts_by_iri, trimmed)?;
    let inbound_adj = build_directional_inbound_adj(&snapshot);

    let mut caller_distances: BTreeMap<String, usize> = BTreeMap::new();
    let mut visited: BTreeSet<String> = resolved.seed_entities.clone();
    let mut queue: VecDeque<(String, usize)> = resolved
        .seed_entities
        .iter()
        .map(|s| (s.clone(), 0usize))
        .collect();

    while let Some((curr, dist)) = queue.pop_front() {
        if dist >= max_depth {
            continue;
        }
        if let Some(incoming) = inbound_adj.get(&curr) {
            for edge in incoming {
                if !edge_allowed_for_target(
                    &snapshot,
                    resolved.allow_modules,
                    &edge.source_iri,
                    &edge.target_iri,
                ) {
                    continue;
                }
                if visited.insert(edge.source_iri.clone()) {
                    caller_distances.insert(edge.source_iri.clone(), dist + 1);
                    queue.push_back((edge.source_iri.clone(), dist + 1));
                }
            }
        }
    }

    let direct_callers: Vec<ImpactEntitySummary> = caller_distances
        .iter()
        .filter(|(_, d)| **d == 1)
        .filter_map(|(id, _)| snapshot.entities.get(id))
        .map(to_impact_entity)
        .collect();
    let direct_caller_count = direct_callers.len();
    let transitive_caller_count = caller_distances.len();

    let mut cap_counts: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut mod_counts: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut affected_endpoints: Vec<ImpactEntitySummary> = Vec::new();
    let mut impacted_classes: BTreeSet<String> = BTreeSet::new();

    for ent_iri in &visited {
        let Some(ent) = snapshot.entities.get(ent_iri) else {
            continue;
        };
        impacted_classes.insert(format!(
            "https://grafr.dev/ontology/core#{}",
            ent.entity_kind
        ));
        impacted_classes.insert("https://grafr.dev/ontology/core#CodeEntity".to_string());

        if let Some(bl) = bindings_by_entity.get(ent_iri) {
            for b in bl {
                cap_counts
                    .entry(b.concept_iri.clone())
                    .or_default()
                    .insert(ent_iri.clone());
            }
        }
        if let Some(ref m_iri) = ent.enclosing_module {
            impacted_classes.insert("https://grafr.dev/ontology/core#Module".to_string());
            mod_counts
                .entry(m_iri.clone())
                .or_default()
                .insert(ent_iri.clone());
            if let Some(bl) = bindings_by_entity.get(m_iri) {
                for b in bl {
                    cap_counts
                        .entry(b.concept_iri.clone())
                        .or_default()
                        .insert(ent_iri.clone());
                }
            }
        }
        if ent.entity_kind == "Endpoint" {
            affected_endpoints.push(to_impact_entity(ent));
        }
    }
    affected_endpoints.sort_by(|a, b| a.entity_iri.cmp(&b.entity_iri));

    let mut affected_capabilities: Vec<ImpactCapabilitySummary> = cap_counts
        .into_iter()
        .map(|(c_iri, ents)| {
            let rec = concepts_by_iri.get(&c_iri);
            ImpactCapabilitySummary {
                pref_label: rec
                    .map(|c| c.pref_label.clone())
                    .unwrap_or_else(|| c_iri.rsplit(':').next().unwrap_or(&c_iri).to_string()),
                definition: rec.and_then(|c| c.definition.clone()),
                affected_entity_count: ents.len(),
                concept_iri: c_iri,
            }
        })
        .collect();
    affected_capabilities.sort_by(|a, b| {
        b.affected_entity_count
            .cmp(&a.affected_entity_count)
            .then_with(|| a.pref_label.cmp(&b.pref_label))
    });

    let mut affected_modules: Vec<ImpactModuleSummary> = mod_counts
        .into_iter()
        .map(|(m_iri, ents)| {
            let repo_path = snapshot
                .entities
                .get(&m_iri)
                .map(|m| m.repo_path.clone())
                .unwrap_or_else(|| m_iri.trim_start_matches("urn:grafr:entity:").to_string());
            ImpactModuleSummary {
                module_iri: m_iri,
                repo_path,
                affected_entity_count: ents.len(),
            }
        })
        .collect();
    affected_modules.sort_by(|a, b| {
        b.affected_entity_count
            .cmp(&a.affected_entity_count)
            .then_with(|| a.repo_path.cmp(&b.repo_path))
    });

    let all_invariants = load_architectural_invariants(worktree_root)?;
    let applicable_invariants: Vec<ArchitecturalInvariantSummary> = all_invariants
        .into_iter()
        .filter(|inv| {
            inv.target_classes.is_empty()
                || inv
                    .target_classes
                    .iter()
                    .any(|tc| impacted_classes.contains(tc))
        })
        .collect();

    let edge_confidence_summary = summarize_edge_confidence(&actual_triples, &visited);

    let risk_level = if affected_capabilities.len() >= 3
        || affected_endpoints.len() >= 2
        || transitive_caller_count >= 8
    {
        "high"
    } else if affected_capabilities.len() >= 2
        || !affected_endpoints.is_empty()
        || transitive_caller_count >= 3
        || edge_confidence_summary.heuristic_edges_in_slice > 0
    {
        "medium"
    } else {
        "low"
    }
    .to_string();

    Ok(ImpactAnalysisReport {
        target_iri: resolved.target_iri,
        target_kind: resolved.target_kind,
        depth: max_depth,
        include_heuristic,
        risk_level,
        direct_caller_count,
        transitive_caller_count,
        direct_callers,
        affected_capabilities,
        affected_endpoints,
        affected_modules,
        applicable_invariants,
        edge_confidence_summary,
    })
}

pub fn trace_flow_in_store(
    store: &GrafrStore,
    raw_target: &str,
    direction: Option<&str>,
    depth: Option<usize>,
    include_heuristic: bool,
) -> Result<TraceFlowReport, String> {
    let trimmed = raw_target.trim();
    if trimmed.is_empty() {
        return Err("`target` must not be empty".to_string());
    }
    let dir = match direction.map(str::trim).filter(|s| !s.is_empty()) {
        None => "both",
        Some(d) if d.eq_ignore_ascii_case("both") => "both",
        Some(d) if d.eq_ignore_ascii_case("upstream") => "upstream",
        Some(d) if d.eq_ignore_ascii_case("downstream") => "downstream",
        Some(other) => {
            return Err(format!(
                "invalid trace_flow direction '{other}'; expected \"both\", \"upstream\", or \"downstream\""
            ));
        }
    };
    let max_depth = depth.unwrap_or(3).clamp(1, 4);

    let vocab_triples = collect_triples(store, GraphKind::Vocabulary)?;
    let semantic_triples = collect_triples(store, GraphKind::Semantic)?;
    let actual_triples = collect_triples(store, GraphKind::Actual)?;

    let concepts_by_iri = build_concept_details(&vocab_triples, &semantic_triples);
    let snapshot = GraphNeighborhoodSnapshot::build(&actual_triples, include_heuristic);
    let resolved = resolve_analysis_target(&snapshot, &concepts_by_iri, trimmed)?;

    let inbound_adj = build_directional_inbound_adj(&snapshot);
    let outbound_adj = build_directional_outbound_adj(&snapshot);

    let mut distances: BTreeMap<String, i32> = BTreeMap::new();
    for seed in &resolved.seed_entities {
        distances.insert(seed.clone(), 0);
    }

    let mut upstream_steps = Vec::new();
    let mut downstream_steps = Vec::new();
    let mut collected_edges: BTreeSet<FlowTraceEdge> = BTreeSet::new();
    let mut slice_entities: BTreeSet<String> = resolved.seed_entities.clone();

    if dir == "upstream" || dir == "both" {
        let mut seen = resolved.seed_entities.clone();
        let mut queue: VecDeque<(String, usize)> = resolved
            .seed_entities
            .iter()
            .map(|s| (s.clone(), 0usize))
            .collect();
        while let Some((curr, d)) = queue.pop_front() {
            if d >= max_depth {
                continue;
            }
            if let Some(incoming) = inbound_adj.get(&curr) {
                for edge in incoming {
                    if !edge_allowed_for_target(
                        &snapshot,
                        resolved.allow_modules,
                        &edge.source_iri,
                        &edge.target_iri,
                    ) {
                        continue;
                    }
                    collected_edges.insert(edge.clone());
                    slice_entities.insert(edge.source_iri.clone());
                    let step_dist = -((d + 1) as i32);
                    if seen.insert(edge.source_iri.clone()) {
                        distances
                            .entry(edge.source_iri.clone())
                            .or_insert(step_dist);
                        let (node_kind, qname, repo_path, doc_summary, _) =
                            describe_flow_node(&snapshot, &edge.source_iri);
                        upstream_steps.push(FlowTraceStep {
                            step_distance: step_dist,
                            from_iri: edge.source_iri.clone(),
                            to_iri: edge.target_iri.clone(),
                            relation_kind: edge.relation_kind.clone(),
                            resolution_confidence: edge.resolution_confidence.clone(),
                            contract_keys: edge.contract_keys.clone(),
                            node_iri: edge.source_iri.clone(),
                            node_kind,
                            qualified_name: qname,
                            repo_path,
                            doc_summary,
                        });
                        queue.push_back((edge.source_iri.clone(), d + 1));
                    }
                }
            }
        }
    }

    if dir == "downstream" || dir == "both" {
        let mut seen = resolved.seed_entities.clone();
        let mut queue: VecDeque<(String, usize)> = resolved
            .seed_entities
            .iter()
            .map(|s| (s.clone(), 0usize))
            .collect();
        while let Some((curr, d)) = queue.pop_front() {
            if d >= max_depth {
                continue;
            }
            if let Some(outgoing) = outbound_adj.get(&curr) {
                for edge in outgoing {
                    if !edge_allowed_for_target(
                        &snapshot,
                        resolved.allow_modules,
                        &edge.source_iri,
                        &edge.target_iri,
                    ) {
                        continue;
                    }
                    collected_edges.insert(edge.clone());
                    slice_entities.insert(edge.target_iri.clone());
                    let step_dist = (d + 1) as i32;
                    if seen.insert(edge.target_iri.clone()) {
                        distances
                            .entry(edge.target_iri.clone())
                            .or_insert(step_dist);
                        let (node_kind, qname, repo_path, doc_summary, _) =
                            describe_flow_node(&snapshot, &edge.target_iri);
                        downstream_steps.push(FlowTraceStep {
                            step_distance: step_dist,
                            from_iri: edge.source_iri.clone(),
                            to_iri: edge.target_iri.clone(),
                            relation_kind: edge.relation_kind.clone(),
                            resolution_confidence: edge.resolution_confidence.clone(),
                            contract_keys: edge.contract_keys.clone(),
                            node_iri: edge.target_iri.clone(),
                            node_kind,
                            qualified_name: qname,
                            repo_path,
                            doc_summary,
                        });
                        queue.push_back((edge.target_iri.clone(), d + 1));
                    }
                }
            }
        }
    }

    let mut nodes: Vec<FlowTraceNode> = distances
        .into_iter()
        .map(|(node_iri, step_distance)| {
            let (node_kind, qualified_name, repo_path, doc_summary, contract_keys) =
                describe_flow_node(&snapshot, &node_iri);
            FlowTraceNode {
                node_iri,
                node_kind,
                qualified_name,
                repo_path,
                doc_summary,
                contract_keys,
                step_distance,
            }
        })
        .collect();
    nodes.sort_by(|a, b| {
        a.step_distance
            .abs()
            .cmp(&b.step_distance.abs())
            .then_with(|| a.node_iri.cmp(&b.node_iri))
    });

    upstream_steps.sort_by(|a, b| {
        a.step_distance
            .abs()
            .cmp(&b.step_distance.abs())
            .then_with(|| a.from_iri.cmp(&b.from_iri))
            .then_with(|| a.relation_kind.cmp(&b.relation_kind))
    });
    downstream_steps.sort_by(|a, b| {
        a.step_distance
            .cmp(&b.step_distance)
            .then_with(|| a.to_iri.cmp(&b.to_iri))
            .then_with(|| a.relation_kind.cmp(&b.relation_kind))
    });

    let edge_confidence_summary = summarize_edge_confidence(&actual_triples, &slice_entities);

    Ok(TraceFlowReport {
        target_iri: resolved.target_iri,
        target_kind: resolved.target_kind,
        direction: dir.to_string(),
        depth: max_depth,
        include_heuristic,
        seed_entities: resolved.seed_entities.into_iter().collect(),
        upstream_steps,
        downstream_steps,
        nodes,
        edges: collected_edges.into_iter().collect(),
        edge_confidence_summary,
    })
}

pub fn get_architecture_diff_in_store(
    worktree_root: &Path,
    store: &GrafrStore,
    baseline: Option<&str>,
    include_heuristic: bool,
) -> Result<ArchitectureDiffReport, String> {
    if let Some(requested) = baseline.map(str::trim).filter(|s| !s.is_empty())
        && requested != "HEAD"
    {
        return Err(format!(
            "get_architecture_diff locks baseline to \"HEAD\"; non-HEAD baseline '{requested}' is forbidden"
        ));
    }

    let head = extract_head_baseline_snapshot(worktree_root).map_err(|e| e.to_string())?;

    let curr_vocab_triples = collect_triples(store, GraphKind::Vocabulary)?;
    let curr_semantic_triples = collect_triples(store, GraphKind::Semantic)?;
    let curr_actual_triples = collect_triples(store, GraphKind::Actual)?;
    let curr_desired_triples = collect_triples(store, GraphKind::Desired)?;

    let curr_concepts = build_concept_details(&curr_vocab_triples, &curr_semantic_triples);
    let curr_bindings = build_bindings_by_entity(&curr_semantic_triples, &curr_concepts);
    let curr_snap = GraphNeighborhoodSnapshot::build(&curr_actual_triples, include_heuristic);

    let head_concepts = build_concept_details(&head.vocabulary_triples, &head.semantic_triples);
    let head_bindings = build_bindings_by_entity(&head.semantic_triples, &head_concepts);
    let head_snap = GraphNeighborhoodSnapshot::build(&head.actual_triples, include_heuristic);

    let mut added_entities = Vec::new();
    let mut removed_entities = Vec::new();
    let mut interface_changed_entities = Vec::new();
    let mut undocumented_public_entities = Vec::new();
    let mut touched_entity_iris = BTreeSet::new();

    for (iri, curr_ent) in &curr_snap.entities {
        if !head_snap.entities.contains_key(iri) {
            touched_entity_iris.insert(iri.clone());
            let summary = to_diff_entity(curr_ent);
            let is_public = curr_ent.visibility.eq_ignore_ascii_case("public")
                || curr_ent.visibility.is_empty();
            if is_public
                && !is_test_entity_record(curr_ent, &curr_snap)
                && !curr_bindings.contains_key(iri)
            {
                undocumented_public_entities.push(summary.clone());
            }
            added_entities.push(summary);
        } else if let Some(head_ent) = head_snap.entities.get(iri)
            && !head_ent.interface_fingerprint.is_empty()
            && !curr_ent.interface_fingerprint.is_empty()
            && head_ent.interface_fingerprint != curr_ent.interface_fingerprint
        {
            touched_entity_iris.insert(iri.clone());
            interface_changed_entities.push(InterfaceChangedEntitySummary {
                entity_iri: iri.clone(),
                entity_kind: curr_ent.entity_kind.clone(),
                repo_path: curr_ent.repo_path.clone(),
                qualified_name: curr_ent.qualified_name.clone(),
                old_fingerprint: head_ent.interface_fingerprint.clone(),
                new_fingerprint: curr_ent.interface_fingerprint.clone(),
            });
        }
    }

    for (iri, head_ent) in &head_snap.entities {
        if !curr_snap.entities.contains_key(iri) {
            touched_entity_iris.insert(iri.clone());
            removed_entities.push(to_diff_entity(head_ent));
        }
    }

    let curr_edges = collect_diff_edges(&curr_snap);
    let head_edges = collect_diff_edges(&head_snap);
    let added_edges: Vec<DiffEdgeSummary> = curr_edges.difference(&head_edges).cloned().collect();
    let removed_edges: Vec<DiffEdgeSummary> = head_edges.difference(&curr_edges).cloned().collect();

    // Detect newly drifted SemanticBindings relative to HEAD.
    let head_drift_by_binding: BTreeMap<String, &ContextBindingSummary> = head_bindings
        .values()
        .flatten()
        .map(|b| (b.binding_iri.clone(), b))
        .collect();
    let head_drift_by_pair: BTreeMap<(&str, &str), &ContextBindingSummary> = head_bindings
        .iter()
        .flat_map(|(subj, list)| {
            list.iter()
                .map(move |b| ((subj.as_str(), b.concept_iri.as_str()), b))
        })
        .collect();

    let mut newly_drifted_bindings = Vec::new();
    for (subj_iri, list) in &curr_bindings {
        for b in list {
            if !b.drift_state.eq_ignore_ascii_case("drifted") {
                continue;
            }
            let prev = head_drift_by_binding
                .get(&b.binding_iri)
                .copied()
                .or_else(|| {
                    head_drift_by_pair
                        .get(&(subj_iri.as_str(), b.concept_iri.as_str()))
                        .copied()
                });
            let prev_state = prev
                .map(|p| p.drift_state.clone())
                .unwrap_or_else(|| "none".to_string());
            if !prev_state.eq_ignore_ascii_case("drifted") {
                touched_entity_iris.insert(subj_iri.clone());
                newly_drifted_bindings.push(DriftedBindingSummary {
                    binding_iri: b.binding_iri.clone(),
                    subject_entity_iri: subj_iri.clone(),
                    concept_iri: b.concept_iri.clone(),
                    curation_state: b.curation_state.clone(),
                    previous_drift_state: prev_state,
                    current_drift_state: b.drift_state.clone(),
                });
            }
        }
    }
    newly_drifted_bindings.sort();

    // Collect out-of-scope paths from active `gr:ScopeFence` operations.
    let out_of_scope_paths = collect_out_of_scope_paths(worktree_root, &curr_desired_triples)?;

    // Collect affected capabilities across touched entities (from both curr and HEAD bindings).
    let mut cap_iris = BTreeSet::new();
    for ent_iri in &touched_entity_iris {
        if let Some(list) = curr_bindings.get(ent_iri) {
            for b in list {
                cap_iris.insert(b.concept_iri.clone());
            }
        }
        if let Some(list) = head_bindings.get(ent_iri) {
            for b in list {
                cap_iris.insert(b.concept_iri.clone());
            }
        }
    }
    let mut affected_capabilities: Vec<String> = cap_iris
        .into_iter()
        .map(|c_iri| {
            curr_concepts
                .get(&c_iri)
                .or_else(|| head_concepts.get(&c_iri))
                .map(|c| c.pref_label.clone())
                .unwrap_or(c_iri)
        })
        .collect();
    affected_capabilities.sort();
    affected_capabilities.dedup();

    let summary = ArchitectureDiffSummary {
        added_entity_count: added_entities.len(),
        removed_entity_count: removed_entities.len(),
        interface_changed_count: interface_changed_entities.len(),
        added_edge_count: added_edges.len(),
        removed_edge_count: removed_edges.len(),
        out_of_scope_count: out_of_scope_paths.len(),
        undocumented_public_count: undocumented_public_entities.len(),
        newly_drifted_binding_count: newly_drifted_bindings.len(),
        affected_capability_count: affected_capabilities.len(),
    };

    Ok(ArchitectureDiffReport {
        baseline: "HEAD".to_string(),
        include_heuristic,
        has_head_commit: head.has_head_commit,
        added_entities,
        removed_entities,
        interface_changed_entities,
        added_edges,
        removed_edges,
        out_of_scope_paths,
        undocumented_public_entities,
        newly_drifted_bindings,
        affected_capabilities,
        summary,
    })
}

fn collect_out_of_scope_paths(
    worktree_root: &Path,
    curr_desired_triples: &[Triple],
) -> Result<Vec<String>, String> {
    let mut paths = BTreeSet::new();
    let gov =
        evaluate_governance_integrity(worktree_root, "HEAD", false).map_err(|e| e.to_string())?;
    for v in gov.violations {
        if matches!(
            v.kind,
            GovernanceViolationKind::OutOfScopeEdit | GovernanceViolationKind::FrozenPathModified
        ) {
            paths.insert(v.path);
        }
    }

    // Also evaluate any uncommitted active ScopeFences in `graph:desired` when baseline desired.trig had none.
    let fences = extract_scope_fences_from_triples(curr_desired_triples);
    if !fences.is_empty() {
        let changed = collect_working_tree_changed_paths(worktree_root, Some("HEAD"))
            .map_err(|e| e.to_string())?;
        for raw_path in changed {
            let norm = raw_path.replace('\\', "/");
            let norm_trimmed = norm.trim_start_matches("./");
            if norm_trimmed == ".grafr/vocabulary.ttl"
                || norm_trimmed == ".grafr/desired.trig"
                || norm_trimmed == ".grafr/plan-draft.trig"
                || (norm_trimmed.starts_with(".grafr/semantic/") && norm_trimmed.ends_with(".trig"))
            {
                continue;
            }
            let eval = evaluate_change_plan_with_context(
                curr_desired_triples,
                &[],
                &[],
                false,
                &PlanEvalContext {
                    changed_repo_paths: Some(vec![norm_trimmed.to_string()]),
                    ..PlanEvalContext::default()
                },
            );
            if eval.operations.iter().any(|op| {
                op.kind == grafr_verify::plan::PlanOperationKind::ScopeFence && !op.satisfied
            }) {
                paths.insert(norm_trimmed.to_string());
            }
        }
    }

    Ok(paths.into_iter().collect())
}

fn collect_diff_edges(snap: &GraphNeighborhoodSnapshot) -> BTreeSet<DiffEdgeSummary> {
    let mut out = BTreeSet::new();
    for rel in &snap.directional_edges {
        out.insert(DiffEdgeSummary {
            source_iri: rel.source_iri.clone(),
            target_iri: rel.target_iri.clone(),
            relation_kind: rel.relation_kind.clone(),
            resolution_confidence: rel.resolution_confidence.clone(),
            contract_keys: Vec::new(),
        });
    }
    for link in &snap.contract_links {
        out.insert(DiffEdgeSummary {
            source_iri: link.source_iri.clone(),
            target_iri: link.target_iri.clone(),
            relation_kind: "communicatesVia".to_string(),
            resolution_confidence: "resolved".to_string(),
            contract_keys: link.shared_contract_keys.clone(),
        });
    }
    out
}

fn to_diff_entity(ent: &RawActualEntity) -> DiffEntitySummary {
    DiffEntitySummary {
        entity_iri: ent.entity_iri.clone(),
        entity_kind: ent.entity_kind.clone(),
        repo_path: ent.repo_path.clone(),
        qualified_name: ent.qualified_name.clone(),
        visibility: ent.visibility.clone(),
        interface_fingerprint: ent.interface_fingerprint.clone(),
    }
}

fn to_impact_entity(ent: &RawActualEntity) -> ImpactEntitySummary {
    ImpactEntitySummary {
        entity_iri: ent.entity_iri.clone(),
        entity_kind: ent.entity_kind.clone(),
        qualified_name: ent.qualified_name.clone(),
        repo_path: ent.repo_path.clone(),
        doc_summary: ent.doc_summary.clone(),
        contract_keys: ent.contract_keys.iter().cloned().collect(),
    }
}

struct ResolvedAnalysisTarget {
    target_iri: String,
    target_kind: String,
    seed_entities: BTreeSet<String>,
    allow_modules: bool,
}

fn resolve_analysis_target(
    snap: &GraphNeighborhoodSnapshot,
    concepts: &BTreeMap<String, DomainConceptDetail>,
    raw: &str,
) -> Result<ResolvedAnalysisTarget, String> {
    let concept_cand = if concepts.contains_key(raw) {
        Some(raw.to_string())
    } else if !raw.contains('/') && !raw.contains('#') && !raw.starts_with("urn:") {
        let slug = domain_concept_iri(raw).as_str().to_string();
        concepts.contains_key(&slug).then_some(slug)
    } else {
        None
    };

    if let Some(c_iri) = concept_cand
        && let Some(concept) = concepts.get(&c_iri)
    {
        let mut seeds: BTreeSet<String> = concept
            .bound_entities
            .iter()
            .filter(|e| snap.entities.contains_key(*e))
            .cloned()
            .collect();
        for child in concepts.values() {
            if child.broader_iris.contains(&c_iri) {
                for ent in &child.bound_entities {
                    if snap.entities.contains_key(ent) {
                        seeds.insert(ent.clone());
                    }
                }
            }
        }
        return Ok(ResolvedAnalysisTarget {
            target_iri: c_iri,
            target_kind: "domain_concept".to_string(),
            seed_entities: seeds,
            allow_modules: true,
        });
    }

    let direct_ent = if snap.entities.contains_key(raw) {
        Some(raw.to_string())
    } else if let Some((path, sym)) = raw.split_once('#') {
        let cand = code_entity_iri(path, sym).as_str().to_string();
        snap.entities.contains_key(&cand).then_some(cand)
    } else {
        let norm = normalize_repo_path(raw);
        let mod_cand = format!("urn:grafr:entity:{norm}");
        snap.entities.contains_key(&mod_cand).then_some(mod_cand)
    };

    if let Some(ent_iri) = direct_ent
        && let Some(ent) = snap.entities.get(&ent_iri)
    {
        if ent.entity_kind == "Module" {
            let children: BTreeSet<String> = snap
                .module_defines
                .get(&ent_iri)
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter(|k| {
                    snap.entities
                        .get(k)
                        .is_some_and(|e| e.entity_kind != "Module")
                })
                .collect();
            let allow_modules = children.is_empty();
            let seeds = if children.is_empty() {
                BTreeSet::from([ent_iri.clone()])
            } else {
                children
            };
            return Ok(ResolvedAnalysisTarget {
                target_iri: ent_iri,
                target_kind: "Module".to_string(),
                seed_entities: seeds,
                allow_modules,
            });
        }
        return Ok(ResolvedAnalysisTarget {
            target_iri: ent_iri.clone(),
            target_kind: ent.entity_kind.clone(),
            seed_entities: BTreeSet::from([ent_iri]),
            allow_modules: false,
        });
    }

    if snap.external_symbols.contains_key(raw) {
        return Ok(ResolvedAnalysisTarget {
            target_iri: raw.to_string(),
            target_kind: "ExternalSymbol".to_string(),
            seed_entities: BTreeSet::from([raw.to_string()]),
            allow_modules: false,
        });
    }

    // Directory path prefix match
    let norm = normalize_repo_path(raw);
    let prefix = format!("{norm}/");
    let path_seeds: BTreeSet<String> = snap
        .entities
        .values()
        .filter(|e| {
            e.entity_kind != "Module" && (e.repo_path == norm || e.repo_path.starts_with(&prefix))
        })
        .map(|e| e.entity_iri.clone())
        .collect();
    if !path_seeds.is_empty() {
        return Ok(ResolvedAnalysisTarget {
            target_iri: format!("urn:grafr:entity:{norm}"),
            target_kind: "repo_path".to_string(),
            seed_entities: path_seeds,
            allow_modules: false,
        });
    }

    Err(format!(
        "target '{raw}' did not match any DomainConcept, CodeEntity, Module, ExternalSymbol, or repository path"
    ))
}

fn build_directional_inbound_adj(
    snap: &GraphNeighborhoodSnapshot,
) -> BTreeMap<String, Vec<FlowTraceEdge>> {
    let mut adj: BTreeMap<String, Vec<FlowTraceEdge>> = BTreeMap::new();
    for rel in &snap.directional_edges {
        adj.entry(rel.target_iri.clone())
            .or_default()
            .push(FlowTraceEdge {
                source_iri: rel.source_iri.clone(),
                target_iri: rel.target_iri.clone(),
                relation_kind: rel.relation_kind.clone(),
                resolution_confidence: rel.resolution_confidence.clone(),
                contract_keys: Vec::new(),
            });
    }
    for link in &snap.contract_links {
        adj.entry(link.target_iri.clone())
            .or_default()
            .push(FlowTraceEdge {
                source_iri: link.source_iri.clone(),
                target_iri: link.target_iri.clone(),
                relation_kind: "communicatesVia".to_string(),
                resolution_confidence: "resolved".to_string(),
                contract_keys: link.shared_contract_keys.clone(),
            });
    }
    adj
}

fn build_directional_outbound_adj(
    snap: &GraphNeighborhoodSnapshot,
) -> BTreeMap<String, Vec<FlowTraceEdge>> {
    let mut adj: BTreeMap<String, Vec<FlowTraceEdge>> = BTreeMap::new();
    for rel in &snap.directional_edges {
        adj.entry(rel.source_iri.clone())
            .or_default()
            .push(FlowTraceEdge {
                source_iri: rel.source_iri.clone(),
                target_iri: rel.target_iri.clone(),
                relation_kind: rel.relation_kind.clone(),
                resolution_confidence: rel.resolution_confidence.clone(),
                contract_keys: Vec::new(),
            });
    }
    for link in &snap.contract_links {
        adj.entry(link.source_iri.clone())
            .or_default()
            .push(FlowTraceEdge {
                source_iri: link.source_iri.clone(),
                target_iri: link.target_iri.clone(),
                relation_kind: "communicatesVia".to_string(),
                resolution_confidence: "resolved".to_string(),
                contract_keys: link.shared_contract_keys.clone(),
            });
    }
    adj
}

fn edge_allowed_for_target(
    snap: &GraphNeighborhoodSnapshot,
    allow_modules: bool,
    src: &str,
    dst: &str,
) -> bool {
    if allow_modules {
        return true;
    }
    let src_is_mod = snap
        .entities
        .get(src)
        .is_some_and(|e| e.entity_kind == "Module");
    let dst_is_mod = snap
        .entities
        .get(dst)
        .is_some_and(|e| e.entity_kind == "Module");
    !src_is_mod && !dst_is_mod
}

fn describe_flow_node(
    snap: &GraphNeighborhoodSnapshot,
    node_iri: &str,
) -> (String, String, Option<String>, Option<String>, Vec<String>) {
    if let Some(ent) = snap.entities.get(node_iri) {
        let qname = if ent.entity_kind == "Module" {
            ent.repo_path.clone()
        } else {
            ent.qualified_name.clone()
        };
        return (
            ent.entity_kind.clone(),
            qname,
            Some(ent.repo_path.clone()),
            ent.doc_summary.clone(),
            ent.contract_keys.iter().cloned().collect(),
        );
    }
    if let Some(ext) = snap.external_symbols.get(node_iri) {
        let qname = match &ext.qualified_name {
            Some(sym) => format!("{}:{}#{sym}", ext.ecosystem, ext.package_name),
            None => format!("{}:{}", ext.ecosystem, ext.package_name),
        };
        return ("ExternalSymbol".to_string(), qname, None, None, Vec::new());
    }
    (
        "CodeEntity".to_string(),
        node_iri.to_string(),
        None,
        None,
        Vec::new(),
    )
}

fn is_test_entity_record(ent: &RawActualEntity, snap: &GraphNeighborhoodSnapshot) -> bool {
    if ent.is_test_entity {
        return true;
    }
    if ent.entity_kind == "Module"
        && let Some(children) = snap.module_defines.get(&ent.entity_iri)
        && !children.is_empty()
        && children
            .iter()
            .all(|c| snap.entities.get(c).is_some_and(|ce| ce.is_test_entity))
    {
        return true;
    }
    false
}

fn entity_kind_slug(kind: &str) -> &'static str {
    match kind {
        "Endpoint" => "endpoint",
        "TypeDefinition" => "type_definition",
        "DataStore" => "data_store",
        "Callable" => "callable",
        "Module" => "module",
        _ => "code_entity",
    }
}

fn primary_concept_hint(
    ent_iri: &str,
    enclosing_module: Option<&str>,
    bindings_by_entity: &BTreeMap<String, Vec<ContextBindingSummary>>,
    concepts_by_iri: &BTreeMap<String, DomainConceptDetail>,
) -> Option<(String, String)> {
    let pick = |iri: &str| -> Option<(String, String)> {
        let list = bindings_by_entity.get(iri)?;
        let chosen = list
            .iter()
            .find(|b| b.curation_state.eq_ignore_ascii_case("curated"))
            .or_else(|| list.first())?;
        let label = concepts_by_iri
            .get(&chosen.concept_iri)
            .map(|c| c.pref_label.clone())
            .unwrap_or_else(|| {
                chosen
                    .concept_iri
                    .rsplit(':')
                    .next()
                    .unwrap_or(&chosen.concept_iri)
                    .to_string()
            });
        Some((chosen.concept_iri.clone(), label))
    };
    pick(ent_iri).or_else(|| enclosing_module.and_then(pick))
}

fn tokenize_search_query(raw: &str) -> Vec<String> {
    raw.split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '|' | '(' | ')' | '[' | ']'))
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn score_search_fields(
    full_lower: &str,
    tokens: &[String],
    exact_names: &[&str],
    primary_names: &[&str],
    alt_or_concept_labels: &[&str],
    contract_keys: &[&str],
    repo_path: Option<&str>,
    rich_descriptions: &[&str],
    extra_hints: &[&str],
) -> Option<(u32, &'static str)> {
    let mut score = 0u32;
    let mut best_prio = 0u8;
    let mut best_reason = "Matched summary";

    let mut note = |prio: u8, reason: &'static str| {
        if prio > best_prio {
            best_prio = prio;
            best_reason = reason;
        }
    };

    if exact_names
        .iter()
        .any(|s| s.trim().to_ascii_lowercase() == full_lower)
    {
        score += 120;
        note(7, "Exact name match");
    }

    for tok in tokens {
        let mut matched_tok = false;
        if primary_names
            .iter()
            .any(|s| s.to_ascii_lowercase().contains(tok))
        {
            score += 40;
            note(6, "Matched name");
            matched_tok = true;
        }
        if alt_or_concept_labels
            .iter()
            .any(|s| s.to_ascii_lowercase().contains(tok))
        {
            score += 30;
            note(5, "Matched concept or alternate label");
            matched_tok = true;
        }
        if contract_keys
            .iter()
            .any(|s| s.to_ascii_lowercase().contains(tok))
        {
            score += 28;
            note(4, "Matched contract");
            matched_tok = true;
        }
        if repo_path.is_some_and(|p| p.to_ascii_lowercase().contains(tok)) {
            score += 20;
            note(3, "Matched file path");
            matched_tok = true;
        }
        if rich_descriptions
            .iter()
            .any(|s| s.to_ascii_lowercase().contains(tok))
        {
            score += 15;
            note(2, "Matched rationale/description");
            matched_tok = true;
        }
        if extra_hints
            .iter()
            .any(|s| s.to_ascii_lowercase().contains(tok))
        {
            score += 8;
            note(1, "Matched hint");
            matched_tok = true;
        }
        if !matched_tok {
            return None;
        }
    }

    (score > 0).then_some((score, best_reason))
}
