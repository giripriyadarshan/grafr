//! Pure read-only pre-flight Change Plan simulation against SHACL Architectural Invariants
//! and deterministic Risk & Confidence Card calculation.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use grafr_core::iri::{
    GR_NAMESPACE, GraphKind, RDF_TYPE_IRI, SKOS_NAMESPACE, code_entity_iri, gr_node, module_iri,
    semantic_binding_iri, structural_relation_iri,
};
use grafr_core::rdf::parse_canonical_turtle;
use oxrdf::{Literal, NamedNode, NamedOrBlankNode, Term, Triple};
use serde::{Deserialize, Serialize};

use crate::plan::draft::read_plan_draft_triples;
use crate::plan::evaluate::{
    ActualGraphIndex, endpoint_matches, parse_desired_operations, summarize_edge_confidence,
};
use crate::plan::model::{
    PlanBackend, PlanOperationKind, ensure_worktree_initialized, normalize_entity_kind,
    normalize_relation_kind, term_as_str,
};
use crate::report::{EdgeConfidenceSummary, ShaclViolation, VerifyError};
use crate::shacl_gate::{filter_and_normalize_actual_relations, run_shacl_validation_triples};
use crate::shapes::collect_shape_ttl_files;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanSimulationReport {
    pub predicted_passed: bool,
    pub new_violations: Vec<ShaclViolation>,
    pub preexisting_violation_count: usize,
    pub risk_level: String,
    pub affected_capabilities: Vec<String>,
    pub affected_endpoints: Vec<String>,
    pub breaking_contract_warnings: Vec<String>,
    pub edge_confidence_summary: EdgeConfidenceSummary,
}

/// Syncs `backend` and simulates either the active `.grafr/desired.trig` (`use_draft == false`)
/// or the staged `.grafr/plan-draft.trig` (`use_draft == true`) without mutating disk state.
pub fn simulate_change_plan_with_backend(
    worktree_root: &Path,
    backend: &PlanBackend<'_>,
    use_draft: bool,
    include_heuristic: bool,
) -> Result<PlanSimulationReport, VerifyError> {
    ensure_worktree_initialized(worktree_root)?;
    backend.sync_worktree(worktree_root)?;

    let ontology = backend.fetch_graph_triples(GraphKind::Ontology)?;
    let vocab = backend.fetch_graph_triples(GraphKind::Vocabulary)?;
    let semantic = backend.fetch_graph_triples(GraphKind::Semantic)?;
    let actual = backend.fetch_graph_triples(GraphKind::Actual)?;

    let candidate_desired = if use_draft {
        let (has_draft, _, triples) = read_plan_draft_triples(worktree_root)?;
        if !has_draft {
            return Err(VerifyError::InvalidPlan(
                "no active Change Plan draft found in .grafr/plan-draft.trig".to_string(),
            ));
        }
        triples
    } else {
        backend.fetch_graph_triples(GraphKind::Desired)?
    };

    simulate_change_plan(
        worktree_root,
        &ontology,
        &vocab,
        &semantic,
        &actual,
        &candidate_desired,
        include_heuristic,
    )
}

/// Builds a pure read-only virtual union graph (`actual` + synthetic `RequireEntity` +
/// `RequireRelation` - `ForbidRelation` - `ForbidEntity`), runs `shacl-rust` over
/// `.grafr/shapes/*.ttl`, and returns a deterministic Risk & Confidence Card.
pub fn simulate_change_plan(
    worktree_root: &Path,
    ontology: &[Triple],
    vocab: &[Triple],
    semantic: &[Triple],
    actual: &[Triple],
    candidate_desired: &[Triple],
    include_heuristic: bool,
) -> Result<PlanSimulationReport, VerifyError> {
    let shapes_dir = worktree_root.join(".grafr/shapes");
    let shape_paths = collect_shape_ttl_files(&shapes_dir)?;
    let mut all_shape_triples = Vec::new();
    for path in &shape_paths {
        let rel = path
            .strip_prefix(worktree_root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/");
        let raw = fs::read_to_string(path)?;
        all_shape_triples.extend(parse_canonical_turtle(&raw, &rel)?);
    }

    // 1. Baseline SHACL violations on existing graph:actual.
    let (norm_base_actual, _) = filter_and_normalize_actual_relations(actual, include_heuristic);
    let baseline_violations = if all_shape_triples.is_empty() {
        Vec::new()
    } else {
        let mut base_data = Vec::with_capacity(
            ontology.len() + vocab.len() + semantic.len() + norm_base_actual.len(),
        );
        base_data.extend_from_slice(ontology);
        base_data.extend_from_slice(vocab);
        base_data.extend_from_slice(semantic);
        base_data.extend(norm_base_actual);
        run_shacl_validation_triples(base_data, all_shape_triples.clone())?
    };

    // 2. Construct read-only virtual union graph.
    let parsed_ops = parse_desired_operations(candidate_desired);
    let base_actual_index = ActualGraphIndex::build(actual, include_heuristic);

    let mut virtual_actual = actual.to_vec();
    let mut virtual_semantic = semantic.to_vec();
    let mut alias_map: BTreeMap<String, String> = BTreeMap::new();
    let mut touched_entities: BTreeSet<String> = BTreeSet::new();
    let mut referenced_concepts: BTreeSet<String> = BTreeSet::new();
    let mut breaking_contract_warnings: Vec<String> = Vec::new();

    let rdf_type = NamedNode::new_unchecked(RDF_TYPE_IRI);

    // Track existing typed entities & modules so we don't duplicate existing metadata unnecessarily.
    let mut existing_typed_iris: BTreeSet<String> =
        base_actual_index.entities.keys().cloned().collect();

    // 2a. Synthesize `RequireEntity` placeholders (including `gr:defines` and `gr:SemanticBinding`).
    for (op_iri, raw) in &parsed_ops {
        if raw.kind != Some(PlanOperationKind::RequireEntity) {
            continue;
        }
        if let Some(ref c) = raw.bound_concept {
            referenced_concepts.insert(c.clone());
        }

        let synthetic_iri = if let Some(ref rb) = raw.realized_by {
            rb.clone()
        } else if let Some(ref te) = raw.target_entity {
            te.clone()
        } else if let (Some(rp), Some(qn)) = (&raw.repo_path, &raw.qualified_name) {
            code_entity_iri(rp, qn).as_str().to_string()
        } else if let Some(ref rp) = raw.repo_path {
            if raw
                .entity_kind
                .as_deref()
                .is_some_and(|k| k.eq_ignore_ascii_case("Module"))
            {
                module_iri(rp).as_str().to_string()
            } else {
                let fallback_sym = op_iri.rsplit(':').next().unwrap_or("PlannedEntity");
                code_entity_iri(rp, fallback_sym).as_str().to_string()
            }
        } else {
            op_iri.clone()
        };

        alias_map.insert(op_iri.clone(), synthetic_iri.clone());
        if let Some(ref te) = raw.target_entity {
            alias_map.insert(te.clone(), synthetic_iri.clone());
        }
        touched_entities.insert(synthetic_iri.clone());

        if !existing_typed_iris.contains(&synthetic_iri)
            && let Ok(ent_node) = NamedNode::new(&synthetic_iri)
        {
            existing_typed_iris.insert(synthetic_iri.clone());
            let kind = raw
                .entity_kind
                .as_deref()
                .and_then(|k| normalize_entity_kind(k).ok())
                .unwrap_or("Callable");

            virtual_actual.push(Triple::new(
                ent_node.clone(),
                rdf_type.clone(),
                gr_node("CodeEntity"),
            ));
            virtual_actual.push(Triple::new(
                ent_node.clone(),
                rdf_type.clone(),
                gr_node(kind),
            ));
            if kind == "Endpoint" {
                virtual_actual.push(Triple::new(
                    ent_node.clone(),
                    rdf_type.clone(),
                    gr_node("Callable"),
                ));
            }
            virtual_actual.push(Triple::new(
                ent_node.clone(),
                gr_node("visibility"),
                Literal::new_simple_literal("public"),
            ));

            if let Some(ref rp) = raw.repo_path {
                virtual_actual.push(Triple::new(
                    ent_node.clone(),
                    gr_node("repoPath"),
                    Literal::new_simple_literal(rp),
                ));
                let mod_node = module_iri(rp);
                let mod_iri_str = mod_node.as_str().to_string();
                touched_entities.insert(mod_iri_str.clone());
                if !existing_typed_iris.contains(&mod_iri_str) {
                    existing_typed_iris.insert(mod_iri_str);
                    virtual_actual.push(Triple::new(
                        mod_node.clone(),
                        rdf_type.clone(),
                        gr_node("CodeEntity"),
                    ));
                    virtual_actual.push(Triple::new(
                        mod_node.clone(),
                        rdf_type.clone(),
                        gr_node("Module"),
                    ));
                    virtual_actual.push(Triple::new(
                        mod_node.clone(),
                        gr_node("repoPath"),
                        Literal::new_simple_literal(rp),
                    ));
                    virtual_actual.push(Triple::new(
                        mod_node.clone(),
                        gr_node("qualifiedName"),
                        Literal::new_simple_literal(rp),
                    ));
                }
                if mod_node != ent_node {
                    virtual_actual.push(Triple::new(
                        mod_node,
                        gr_node("defines"),
                        ent_node.clone(),
                    ));
                }
            } else if let Some(mod_prefix) = infer_module_from_entity_iri(&synthetic_iri)
                && let Ok(mod_node) = NamedNode::new(&mod_prefix)
                && mod_node != ent_node
            {
                touched_entities.insert(mod_prefix.clone());
                if !existing_typed_iris.contains(&mod_prefix) {
                    existing_typed_iris.insert(mod_prefix.clone());
                    virtual_actual.push(Triple::new(
                        mod_node.clone(),
                        rdf_type.clone(),
                        gr_node("CodeEntity"),
                    ));
                    virtual_actual.push(Triple::new(
                        mod_node.clone(),
                        rdf_type.clone(),
                        gr_node("Module"),
                    ));
                }
                virtual_actual.push(Triple::new(mod_node, gr_node("defines"), ent_node.clone()));
            }

            if let Some(ref qn) = raw.qualified_name {
                virtual_actual.push(Triple::new(
                    ent_node.clone(),
                    gr_node("qualifiedName"),
                    Literal::new_simple_literal(qn),
                ));
            }
            for role_iri in &raw.required_roles {
                if let Ok(role_node) = NamedNode::new(role_iri) {
                    virtual_actual.push(Triple::new(
                        ent_node.clone(),
                        gr_node("hasRole"),
                        role_node,
                    ));
                }
            }

            if let Some(ref concept_iri) = raw.bound_concept
                && let Ok(concept_node) = NamedNode::new(concept_iri)
            {
                let binding_node = semantic_binding_iri(&synthetic_iri, concept_iri);
                virtual_semantic.push(Triple::new(
                    binding_node.clone(),
                    rdf_type.clone(),
                    gr_node("SemanticBinding"),
                ));
                virtual_semantic.push(Triple::new(
                    binding_node.clone(),
                    gr_node("subjectEntity"),
                    ent_node,
                ));
                virtual_semantic.push(Triple::new(
                    binding_node.clone(),
                    gr_node("boundConcept"),
                    concept_node,
                ));
                virtual_semantic.push(Triple::new(
                    binding_node,
                    gr_node("curationState"),
                    Literal::new_simple_literal("curated"),
                ));
            }
        }
    }

    // 2b. Apply `ForbidEntity` removals + collect breaking contract warnings.
    let mut removed_entities: BTreeSet<String> = BTreeSet::new();
    for raw in parsed_ops.values() {
        if raw.kind != Some(PlanOperationKind::ForbidEntity) {
            continue;
        }
        let Some(ref raw_target) = raw.target_entity else {
            continue;
        };
        let resolved_target = alias_map.get(raw_target).unwrap_or(raw_target);
        touched_entities.insert(resolved_target.clone());
        for ent_iri in base_actual_index.entities.keys() {
            if endpoint_matches(ent_iri, resolved_target) {
                removed_entities.insert(ent_iri.clone());
                touched_entities.insert(ent_iri.clone());
            }
        }
    }

    if !removed_entities.is_empty() {
        let endpoint_cls = format!("{GR_NAMESPACE}Endpoint");
        for ent_iri in &removed_entities {
            if let Some(ent) = base_actual_index.entities.get(ent_iri)
                && (ent.types.contains(&endpoint_cls) || !ent.contract_keys.is_empty())
            {
                breaking_contract_warnings.push(format!(
                    "ForbidEntity removes contract-bearing entity <{ent_iri}>"
                ));
            }
        }
        // Check inbound contract callers to removed entities.
        for t in &virtual_actual {
            let pred = t.predicate.as_str();
            if (pred.ends_with("#communicatesVia")
                || pred.ends_with("#callsEndpoint")
                || pred.ends_with("#readsFrom")
                || pred.ends_with("#writesTo"))
                && let (NamedOrBlankNode::NamedNode(s), Term::NamedNode(o)) =
                    (&t.subject, &t.object)
                && removed_entities.contains(o.as_str())
                && !removed_entities.contains(s.as_str())
            {
                breaking_contract_warnings.push(format!(
                    "Removing <{}> may break contract caller <{}>",
                    o.as_str(),
                    s.as_str()
                ));
            }
        }

        let removed_rel_iris = collect_reified_relation_iris(&virtual_actual, |src, dst, _kind| {
            removed_entities.contains(src) || removed_entities.contains(dst)
        });

        virtual_actual.retain(|t| {
            if let NamedOrBlankNode::NamedNode(ref s) = t.subject
                && (removed_entities.contains(s.as_str()) || removed_rel_iris.contains(s.as_str()))
            {
                return false;
            }
            if let Term::NamedNode(ref o) = t.object
                && (removed_entities.contains(o.as_str()) || removed_rel_iris.contains(o.as_str()))
            {
                return false;
            }
            true
        });
    }

    // 2c. Apply `ForbidRelation` removals.
    for raw in parsed_ops.values() {
        if raw.kind != Some(PlanOperationKind::ForbidRelation) {
            continue;
        }
        let (Some(raw_src), Some(raw_dst)) = (&raw.relation_source, &raw.relation_target) else {
            continue;
        };
        let src = alias_map.get(raw_src).unwrap_or(raw_src).clone();
        let dst = alias_map.get(raw_dst).unwrap_or(raw_dst).clone();
        touched_entities.insert(src.clone());
        touched_entities.insert(dst.clone());
        let expected_kind = raw.relation_kind.as_deref();

        let removed_rel_iris =
            collect_reified_relation_iris(&virtual_actual, |r_src, r_dst, r_kind| {
                endpoint_matches(r_src, &src)
                    && endpoint_matches(r_dst, &dst)
                    && expected_kind.is_none_or(|exp| r_kind.eq_ignore_ascii_case(exp))
            });

        virtual_actual.retain(|t| {
            if let NamedOrBlankNode::NamedNode(ref s) = t.subject {
                if removed_rel_iris.contains(s.as_str()) {
                    return false;
                }
                if let Term::NamedNode(ref o) = t.object
                    && let Some(direct_kind) = direct_relation_predicate_kind(t.predicate.as_str())
                    && endpoint_matches(s.as_str(), &src)
                    && endpoint_matches(o.as_str(), &dst)
                    && expected_kind.is_none_or(|exp| {
                        direct_kind.eq_ignore_ascii_case(exp)
                            || (exp.eq_ignore_ascii_case("calls") && direct_kind == "dependsOn")
                    })
                {
                    return false;
                }
            }
            true
        });
    }

    // 2d. Apply `RequireRelation` additions & `RequireContract` / `FreezeInterface` checks.
    for raw in parsed_ops.values() {
        if let Some(ref c) = raw.bound_concept {
            referenced_concepts.insert(c.clone());
        }
        match raw.kind {
            Some(PlanOperationKind::RequireRelation) => {
                let (Some(raw_src), Some(raw_dst)) = (&raw.relation_source, &raw.relation_target)
                else {
                    continue;
                };
                let src = alias_map.get(raw_src).unwrap_or(raw_src).clone();
                let dst = alias_map.get(raw_dst).unwrap_or(raw_dst).clone();
                touched_entities.insert(src.clone());
                touched_entities.insert(dst.clone());
                let kind = raw
                    .relation_kind
                    .as_deref()
                    .and_then(|k| normalize_relation_kind(k).ok())
                    .unwrap_or("dependsOn");

                if let (Ok(src_node), Ok(dst_node)) = (NamedNode::new(&src), NamedNode::new(&dst)) {
                    let rel_iri = structural_relation_iri(&src, kind, &dst);
                    virtual_actual.push(Triple::new(
                        rel_iri.clone(),
                        rdf_type.clone(),
                        gr_node("StructuralRelation"),
                    ));
                    virtual_actual.push(Triple::new(
                        rel_iri.clone(),
                        gr_node("relationSource"),
                        src_node.clone(),
                    ));
                    virtual_actual.push(Triple::new(
                        rel_iri.clone(),
                        gr_node("relationTarget"),
                        dst_node.clone(),
                    ));
                    virtual_actual.push(Triple::new(
                        rel_iri.clone(),
                        gr_node("relationKind"),
                        Literal::new_simple_literal(kind),
                    ));
                    virtual_actual.push(Triple::new(
                        rel_iri,
                        gr_node("resolutionConfidence"),
                        Literal::new_simple_literal("resolved"),
                    ));
                    virtual_actual.push(Triple::new(src_node, gr_node(kind), dst_node));
                }
            }
            Some(PlanOperationKind::RequireContract) => {
                if let Some(ref target) = raw.target_entity {
                    let resolved = alias_map.get(target).unwrap_or(target);
                    touched_entities.insert(resolved.clone());
                    if let (Some(key), Ok(ent_node)) =
                        (&raw.required_contract_key, NamedNode::new(resolved))
                    {
                        virtual_actual.push(Triple::new(
                            ent_node,
                            gr_node("contractKey"),
                            Literal::new_simple_literal(key),
                        ));
                    }
                }
            }
            Some(PlanOperationKind::FreezeInterface) => {
                if let Some(ref target) = raw.target_entity {
                    let resolved = alias_map.get(target).unwrap_or(target);
                    touched_entities.insert(resolved.clone());
                    if let Some(ref expected_fp) = raw.expected_fingerprint {
                        match base_actual_index
                            .entities
                            .get(resolved)
                            .and_then(|e| e.interface_fingerprint.as_deref())
                        {
                            None => breaking_contract_warnings.push(format!(
                                "FreezeInterface target <{resolved}> does not exist in urn:grafr:graph:actual"
                            )),
                            Some(obs) if obs != expected_fp => breaking_contract_warnings.push(
                                format!(
                                    "FreezeInterface target <{resolved}> interfaceFingerprint drifted from {expected_fp} to {obs}"
                                ),
                            ),
                            Some(_) => {}
                        }
                    }
                }
            }
            Some(PlanOperationKind::IntentSpec) => {
                if let Some(ref target) = raw.target_entity {
                    let resolved = alias_map.get(target).unwrap_or(target);
                    touched_entities.insert(resolved.clone());
                }
            }
            Some(PlanOperationKind::RequireTest | PlanOperationKind::AcceptanceCriterion) => {
                if let Some(ref target) = raw.required_test_target {
                    let resolved = alias_map.get(target).unwrap_or(target);
                    touched_entities.insert(resolved.clone());
                }
            }
            _ => {}
        }
    }

    // 3. Normalize virtual actual graph and execute SHACL validation.
    let (normalized_virtual_actual, _) =
        filter_and_normalize_actual_relations(&virtual_actual, include_heuristic);

    let simulated_violations = if all_shape_triples.is_empty() {
        Vec::new()
    } else {
        let mut sim_data = Vec::with_capacity(
            ontology.len() + vocab.len() + virtual_semantic.len() + normalized_virtual_actual.len(),
        );
        sim_data.extend_from_slice(ontology);
        sim_data.extend_from_slice(vocab);
        sim_data.extend(virtual_semantic.clone());
        sim_data.extend(normalized_virtual_actual.clone());
        run_shacl_validation_triples(sim_data, all_shape_triples)?
    };

    let baseline_keys: BTreeSet<(&str, Option<&str>, &str, &str)> = baseline_violations
        .iter()
        .map(|v| {
            (
                v.focus_node.as_str(),
                v.source_shape.as_deref(),
                v.constraint_component.as_str(),
                v.message.as_str(),
            )
        })
        .collect();

    let new_violations: Vec<ShaclViolation> = simulated_violations
        .into_iter()
        .filter(|v| {
            !baseline_keys.contains(&(
                v.focus_node.as_str(),
                v.source_shape.as_deref(),
                v.constraint_component.as_str(),
                v.message.as_str(),
            ))
        })
        .collect();

    // 4. Compute affected capabilities, affected endpoints, and edge confidence slice.
    let virtual_index = ActualGraphIndex::build(&normalized_virtual_actual, include_heuristic);
    let mut expanded_slice = touched_entities.clone();
    for ent_iri in &touched_entities {
        // Expand 1 hop across normalized virtual actual edges.
        for t in &normalized_virtual_actual {
            if let (NamedOrBlankNode::NamedNode(s), Term::NamedNode(o)) = (&t.subject, &t.object)
                && direct_relation_predicate_kind(t.predicate.as_str()).is_some()
            {
                if s.as_str() == ent_iri {
                    expanded_slice.insert(o.as_str().to_string());
                } else if o.as_str() == ent_iri {
                    expanded_slice.insert(s.as_str().to_string());
                }
            }
        }
    }

    let endpoint_cls = format!("{GR_NAMESPACE}Endpoint");
    let mut affected_endpoints = BTreeSet::new();
    for ent_iri in &expanded_slice {
        if let Some(ent) = virtual_index.entities.get(ent_iri)
            && ent.types.contains(&endpoint_cls)
        {
            affected_endpoints.insert(ent_iri.clone());
        }
    }

    let concept_labels = collect_concept_labels(vocab);
    collect_bound_concepts_for_entities(
        &virtual_semantic,
        &expanded_slice,
        &mut referenced_concepts,
    );
    let mut affected_capabilities: Vec<String> = referenced_concepts
        .into_iter()
        .map(|c| concept_labels.get(&c).cloned().unwrap_or(c))
        .collect();
    affected_capabilities.sort();
    affected_capabilities.dedup();

    let affected_endpoints: Vec<String> = affected_endpoints.into_iter().collect();
    breaking_contract_warnings.sort();
    breaking_contract_warnings.dedup();

    let edge_confidence_summary = summarize_edge_confidence(&virtual_actual, &expanded_slice);

    let risk_level = if !new_violations.is_empty() || !breaking_contract_warnings.is_empty() {
        "high".to_string()
    } else if !affected_endpoints.is_empty()
        || edge_confidence_summary.heuristic_edges_in_slice > 0
        || affected_capabilities.len() >= 2
    {
        "medium".to_string()
    } else {
        "low".to_string()
    };

    Ok(PlanSimulationReport {
        predicted_passed: new_violations.is_empty(),
        new_violations,
        preexisting_violation_count: baseline_violations.len(),
        risk_level,
        affected_capabilities,
        affected_endpoints,
        breaking_contract_warnings,
        edge_confidence_summary,
    })
}

fn infer_module_from_entity_iri(iri: &str) -> Option<String> {
    if !iri.starts_with("urn:grafr:entity:") {
        return None;
    }
    iri.split_once('#').map(|(m, _)| m.to_string())
}

fn direct_relation_predicate_kind(pred: &str) -> Option<&'static str> {
    let local = pred.strip_prefix(GR_NAMESPACE)?;
    match local {
        "calls" => Some("calls"),
        "dependsOn" => Some("dependsOn"),
        "communicatesVia" => Some("communicatesVia"),
        "implements" => Some("implements"),
        "extends" => Some("extends"),
        "readsFrom" => Some("readsFrom"),
        "writesTo" => Some("writesTo"),
        "callsEndpoint" => Some("callsEndpoint"),
        "publishesTo" => Some("publishesTo"),
        "subscribesTo" => Some("subscribesTo"),
        _ => None,
    }
}

fn collect_reified_relation_iris(
    triples: &[Triple],
    predicate: impl Fn(&str, &str, &str) -> bool,
) -> BTreeSet<String> {
    let cls_struct_rel = format!("{GR_NAMESPACE}StructuralRelation");
    let p_rel_source = format!("{GR_NAMESPACE}relationSource");
    let p_rel_target = format!("{GR_NAMESPACE}relationTarget");
    let p_rel_kind = format!("{GR_NAMESPACE}relationKind");

    let mut rel_iris = BTreeSet::new();
    for t in triples {
        if t.predicate.as_str() == RDF_TYPE_IRI
            && let (NamedOrBlankNode::NamedNode(s), Term::NamedNode(o)) = (&t.subject, &t.object)
            && o.as_str() == cls_struct_rel
        {
            rel_iris.insert(s.as_str().to_string());
        }
    }

    #[derive(Default)]
    struct Tmp {
        src: Option<String>,
        dst: Option<String>,
        kind: Option<String>,
    }
    let mut map: BTreeMap<String, Tmp> = BTreeMap::new();
    for t in triples {
        let NamedOrBlankNode::NamedNode(s) = &t.subject else {
            continue;
        };
        if !rel_iris.contains(s.as_str()) {
            continue;
        }
        let entry = map.entry(s.as_str().to_string()).or_default();
        let p = t.predicate.as_str();
        if p == p_rel_source {
            if let Term::NamedNode(o) = &t.object {
                entry.src = Some(o.as_str().to_string());
            }
        } else if p == p_rel_target {
            if let Term::NamedNode(o) = &t.object {
                entry.dst = Some(o.as_str().to_string());
            }
        } else if p == p_rel_kind
            && let Some(v) = term_as_str(&t.object)
        {
            entry.kind = Some(v.to_string());
        }
    }

    let mut matched = BTreeSet::new();
    for (iri, tmp) in map {
        if let (Some(src), Some(dst)) = (tmp.src, tmp.dst) {
            let kind = tmp.kind.as_deref().unwrap_or("");
            if predicate(&src, &dst, kind) {
                matched.insert(iri);
            }
        }
    }
    matched
}

fn collect_concept_labels(vocab_triples: &[Triple]) -> BTreeMap<String, String> {
    let p_pref = format!("{SKOS_NAMESPACE}prefLabel");
    let mut labels = BTreeMap::new();
    for t in vocab_triples {
        if t.predicate.as_str() == p_pref
            && let (NamedOrBlankNode::NamedNode(s), Term::Literal(l)) = (&t.subject, &t.object)
        {
            labels.insert(s.as_str().to_string(), l.value().to_string());
        }
    }
    labels
}

fn collect_bound_concepts_for_entities(
    semantic_triples: &[Triple],
    entities: &BTreeSet<String>,
    out_concepts: &mut BTreeSet<String>,
) {
    let p_subj = format!("{GR_NAMESPACE}subjectEntity");
    let p_bound = format!("{GR_NAMESPACE}boundConcept");

    let mut binding_subj: BTreeMap<String, String> = BTreeMap::new();
    let mut binding_concept: BTreeMap<String, String> = BTreeMap::new();

    for t in semantic_triples {
        let NamedOrBlankNode::NamedNode(s) = &t.subject else {
            continue;
        };
        let p = t.predicate.as_str();
        if p == p_subj {
            if let Term::NamedNode(o) = &t.object {
                binding_subj.insert(s.as_str().to_string(), o.as_str().to_string());
            }
        } else if p == p_bound
            && let Term::NamedNode(o) = &t.object
        {
            binding_concept.insert(s.as_str().to_string(), o.as_str().to_string());
        }
    }

    for (b_iri, ent_iri) in binding_subj {
        if entities.contains(&ent_iri)
            && let Some(c_iri) = binding_concept.get(&b_iri)
        {
            out_concepts.insert(c_iri.clone());
        }
    }
}
