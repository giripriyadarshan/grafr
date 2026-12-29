//! Non-technical explorer endpoints:
//! - `GET /api/v1/graph/search` — multi-token global search with C4 navigation hints
//! - `GET /api/v1/graph/flow` — bounded directional flow trace including cross-language `ContractLink`s
//! - `GET /api/v1/graph/impact` — reverse BFS blast radius & applicable SHACL guardrails
//! - `GET /api/v1/graph/paths` — bounded shortest-path finder across structural & directional contract links
//! - `GET /api/v1/graph/overview` — executive summary, data access matrix, vendor footprint & guardrails
//! - `GET /api/v1/entity/source` — strictly path-confined source code peek

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fs;
use std::path::{Component, Path};
use std::sync::Arc;

use axum::{
    Json,
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use grafr_core::iri::{
    GR_NAMESPACE, GraphKind, RDF_TYPE_IRI, SHACL_NAMESPACE, code_entity_iri, domain_concept_iri,
    module_iri, normalize_repo_path,
};
use grafr_core::rdf::parse_canonical_turtle;
use grafr_kernel::path_guard::{is_components_within_root, normalize_lexical_components};
use grafr_mcp::context::{
    AffectedCallerSummary, ArchitecturalInvariantSummary, ContextBindingSummary,
    ContextContractLink, ContextEntitySummary, ContextExternalSymbolSummary,
    ContextRelationSummary, DomainConceptDetail, collect_all_shape_files,
};
use grafr_mcp::get_architecture_diff_in_store;
use grafr_verify::plan::EvaluatedPlanOperation;
use grafr_verify::receipt::humanize_iri;
use grafr_verify::report::ShaclViolation;
use oxrdf::{NamedOrBlankNode, Term};
use serde::{Deserialize, Serialize};

use crate::ServerState;
use crate::export::{
    ExecutiveSummary, PortalConcept, PortalDataAccessEntry, PortalGuardrail, PortalVendorEntry,
    build_static_portal_snapshot,
};
use crate::graph::{
    HierarchyEdge, HierarchyNode, MAX_VISIBLE_ITEMS, WorkspaceGraphSnapshot, bad_request,
    build_entity_hierarchy_node, build_external_symbol_hierarchy_node, humanize_display_name,
    internal_error, is_excluded_test_entity, ordered_badges, resolve_concept_summary,
    resolve_entity_summary,
};
use crate::neighborhood::NeighborhoodQueryParams;

const MAX_FLOW_VISIBLE_NODES: usize = 70;
const MAX_SOURCE_SNIPPET_LINES: usize = 150;

#[derive(Debug, Default, Deserialize)]
pub struct SearchQueryParams {
    #[serde(default)]
    pub q: String,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub include_tests: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchResultItem {
    pub id: String,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entity_kind: Option<String>,
    pub display_name: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary_source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo_path: Option<String>,
    pub navigation_level: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_concept_iri: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_concept_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_module_iri: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_module_label: Option<String>,
    pub badges: Vec<String>,
    pub match_reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphSearchResponse {
    pub query: String,
    pub scope: String,
    pub total_matches: usize,
    pub results: Vec<SearchResultItem>,
}

#[derive(Debug, Deserialize)]
pub struct FlowQueryParams {
    #[serde(alias = "target", alias = "uri")]
    pub iri: String,
    #[serde(default)]
    pub direction: Option<String>,
    #[serde(default)]
    pub depth: Option<usize>,
    #[serde(default)]
    pub include_heuristic: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowStepSummary {
    pub node_id: String,
    pub display_name: String,
    pub kind: String,
    pub distance: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub via_verb: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowNode {
    #[serde(flatten)]
    pub node: HierarchyNode,
    pub step_distance: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowEdge {
    #[serde(flatten)]
    pub edge: HierarchyEdge,
    pub verb_label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowGraphResponse {
    pub focal_iri: String,
    pub focal_label: String,
    pub direction: String,
    pub depth: usize,
    pub include_heuristic: bool,
    pub total_visible_items: usize,
    pub truncated: bool,
    pub hidden_node_count: usize,
    pub hidden_edge_count: usize,
    pub nodes: Vec<FlowNode>,
    pub edges: Vec<FlowEdge>,
    pub upstream_steps: Vec<FlowStepSummary>,
    pub downstream_steps: Vec<FlowStepSummary>,
}

#[derive(Debug, Deserialize)]
pub struct ImpactQueryParams {
    #[serde(alias = "target", alias = "uri")]
    pub iri: String,
    #[serde(default)]
    pub depth: Option<usize>,
    #[serde(default)]
    pub include_heuristic: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImpactCapabilitySummary {
    pub concept_iri: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub definition: Option<String>,
    pub affected_entity_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImpactEntityRef {
    pub entity_iri: String,
    pub display_name: String,
    pub entity_kind: String,
    pub repo_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    pub contract_keys: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImpactModuleSummary {
    pub module_iri: String,
    pub repo_path: String,
    pub affected_entity_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImpactAnalysisResponse {
    pub target_iri: String,
    pub target_label: String,
    pub target_kind: String,
    pub risk_level: String,
    pub risk_summary: String,
    pub direct_caller_count: usize,
    pub transitive_caller_count: usize,
    pub affected_capabilities: Vec<ImpactCapabilitySummary>,
    pub affected_endpoints: Vec<ImpactEntityRef>,
    pub affected_modules: Vec<ImpactModuleSummary>,
    pub direct_callers: Vec<ImpactEntityRef>,
    pub applicable_invariants: Vec<ArchitecturalInvariantSummary>,
}

#[derive(Debug, Deserialize)]
pub struct EntitySourceQueryParams {
    #[serde(alias = "target", alias = "uri")]
    pub iri: String,
    #[serde(default)]
    pub context_lines: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntitySourceResponse {
    pub iri: String,
    pub repo_path: String,
    pub language: String,
    pub start_line: u32,
    pub end_line: u32,
    pub highlight_start_line: u32,
    pub highlight_end_line: u32,
    pub snippet: String,
    pub truncated: bool,
}

fn not_found(msg: &str) -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(serde_json::json!({ "error": msg })),
    )
        .into_response()
}

fn forbidden(msg: &str) -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(serde_json::json!({ "error": msg })),
    )
        .into_response()
}

pub async fn search_graph(
    State(state): State<ServerState>,
    Query(params): Query<SearchQueryParams>,
) -> Response {
    let scope = params
        .scope
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("all")
        .to_ascii_lowercase();
    if !matches!(scope.as_str(), "all" | "concept" | "module" | "symbol") {
        return bad_request(&format!(
            "invalid search `scope` '{scope}'; expected all, concept, module, or symbol"
        ));
    }
    let limit = params.limit.unwrap_or(25).clamp(1, 100);
    let query = params.q.trim().to_string();
    if query.is_empty() {
        return (
            StatusCode::OK,
            Json(GraphSearchResponse {
                query,
                scope,
                total_matches: 0,
                results: Vec::new(),
            }),
        )
            .into_response();
    }

    let include_tests = params.include_tests;
    let handle = state.handle.clone();
    let cache = Arc::clone(&state.snapshot_cache);
    let res = tokio::task::spawn_blocking(move || {
        let snap = cache.get_or_load(&handle, false)?;
        Ok::<GraphSearchResponse, String>(compute_graph_search(
            &snap,
            &query,
            &scope,
            limit,
            include_tests,
        ))
    })
    .await;

    match res {
        Ok(Ok(report)) => (StatusCode::OK, Json(report)).into_response(),
        Ok(Err(msg)) => bad_request(&msg),
        Err(join_err) => internal_error(&join_err.to_string()),
    }
}

pub async fn get_flow(
    State(state): State<ServerState>,
    Query(params): Query<FlowQueryParams>,
) -> Response {
    let iri = params.iri.trim().to_string();
    if iri.is_empty() {
        return bad_request("`iri` query parameter must not be empty");
    }
    let direction = params
        .direction
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("both")
        .to_ascii_lowercase();
    if !matches!(direction.as_str(), "both" | "upstream" | "downstream") {
        return bad_request(&format!(
            "invalid flow `direction` '{direction}'; expected both, upstream, or downstream"
        ));
    }
    let depth = params.depth.unwrap_or(3).clamp(1, 4);
    let include_heuristic = params.include_heuristic;
    let handle = state.handle.clone();
    let cache = Arc::clone(&state.snapshot_cache);

    let res = tokio::task::spawn_blocking(move || {
        let snap = cache.get_or_load(&handle, include_heuristic)?;
        compute_flow_graph(&snap, &iri, &direction, depth, include_heuristic)
    })
    .await;

    match res {
        Ok(Ok(report)) => (StatusCode::OK, Json(report)).into_response(),
        Ok(Err(msg)) => not_found(&msg),
        Err(join_err) => internal_error(&join_err.to_string()),
    }
}

pub async fn get_impact(
    State(state): State<ServerState>,
    Query(params): Query<ImpactQueryParams>,
) -> Response {
    let iri = params.iri.trim().to_string();
    if iri.is_empty() {
        return bad_request("`iri` query parameter must not be empty");
    }
    let depth = params.depth.unwrap_or(3).clamp(1, 4);
    let include_heuristic = params.include_heuristic;
    let handle = state.handle.clone();
    let cache = Arc::clone(&state.snapshot_cache);

    let res = tokio::task::spawn_blocking(move || {
        let root = handle.worktree_root().to_path_buf();
        let snap = cache
            .get_or_load(&handle, include_heuristic)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let invariants = cache
            .get_or_load_invariants(&root)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
        compute_impact_analysis(&snap, &invariants, &iri, depth)
    })
    .await;

    match res {
        Ok(Ok(report)) => (StatusCode::OK, Json(report)).into_response(),
        Ok(Err((code, msg))) => (code, Json(serde_json::json!({ "error": msg }))).into_response(),
        Err(join_err) => internal_error(&join_err.to_string()),
    }
}

pub async fn get_entity_source(
    State(state): State<ServerState>,
    Query(params): Query<EntitySourceQueryParams>,
) -> Response {
    let iri = params.iri.trim().to_string();
    if iri.is_empty() {
        return bad_request("`iri` query parameter must not be empty");
    }
    let context_lines = params.context_lines.unwrap_or(3).min(10);
    let handle = state.handle.clone();
    let cache = Arc::clone(&state.snapshot_cache);

    let res = tokio::task::spawn_blocking(move || {
        let root = handle.worktree_root().to_path_buf();
        let snap = cache
            .get_or_load(&handle, false)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
        load_entity_source(&root, &snap, &iri, context_lines)
    })
    .await;

    match res {
        Ok(Ok(payload)) => (StatusCode::OK, Json(payload)).into_response(),
        Ok(Err((StatusCode::NOT_FOUND, msg))) => not_found(&msg),
        Ok(Err((StatusCode::FORBIDDEN, msg))) => forbidden(&msg),
        Ok(Err((code, msg))) => (code, Json(serde_json::json!({ "error": msg }))).into_response(),
        Err(join_err) => internal_error(&join_err.to_string()),
    }
}

fn tokenize_query(raw: &str) -> Vec<String> {
    raw.split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '|' | '(' | ')' | '[' | ']'))
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect()
}

struct SearchHaystack<'a> {
    exact_names: &'a [&'a str],
    primary_names: &'a [&'a str],
    alt_labels: &'a [&'a str],
    contract_keys: &'a [&'a str],
    repo_path: Option<&'a str>,
    rich_descriptions: &'a [&'a str],
    synth_summary: Option<&'a str>,
}

fn score_search_candidate(
    full_lower: &str,
    tokens: &[String],
    haystack: &SearchHaystack<'_>,
) -> Option<(u32, &'static str)> {
    let mut score = 0u32;
    let mut best_priority = 0u8;
    let mut best_reason = "Matched summary";

    let mut note_reason = |prio: u8, reason: &'static str| {
        if prio > best_priority {
            best_priority = prio;
            best_reason = reason;
        }
    };

    if haystack
        .exact_names
        .iter()
        .any(|s| s.trim().to_ascii_lowercase() == full_lower)
    {
        score += 120;
        note_reason(7, "Exact name match");
    }

    for tok in tokens {
        let mut matched_token = false;
        if haystack
            .primary_names
            .iter()
            .any(|s| s.to_ascii_lowercase().contains(tok))
        {
            score += 40;
            note_reason(6, "Matched name");
            matched_token = true;
        }
        if haystack
            .alt_labels
            .iter()
            .any(|s| s.to_ascii_lowercase().contains(tok))
        {
            score += 30;
            note_reason(5, "Matched alternate label");
            matched_token = true;
        }
        if haystack
            .contract_keys
            .iter()
            .any(|s| s.to_ascii_lowercase().contains(tok))
        {
            score += 28;
            note_reason(4, "Matched API/DB contract");
            matched_token = true;
        }
        if haystack
            .repo_path
            .is_some_and(|p| p.to_ascii_lowercase().contains(tok))
        {
            score += 20;
            note_reason(3, "Matched file path");
            matched_token = true;
        }
        if haystack
            .rich_descriptions
            .iter()
            .any(|s| s.to_ascii_lowercase().contains(tok))
        {
            score += 15;
            note_reason(2, "Matched description");
            matched_token = true;
        }
        if haystack
            .synth_summary
            .is_some_and(|s| s.to_ascii_lowercase().contains(tok))
        {
            score += 8;
            note_reason(1, "Matched summary");
            matched_token = true;
        }
        if !matched_token {
            return None;
        }
    }

    (score > 0).then_some((score, best_reason))
}

fn primary_concept_for_entity(
    snap: &WorkspaceGraphSnapshot,
    ent_iri: &str,
    enclosing_module: Option<&str>,
) -> Option<(String, String)> {
    let pick = |iri: &str| -> Option<(String, String)> {
        let bindings = snap.bindings_by_entity.get(iri)?;
        let curated = bindings
            .iter()
            .find(|b| b.curation_state.eq_ignore_ascii_case("curated"));
        let chosen = curated.or_else(|| bindings.first())?;
        let label = snap
            .concepts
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

fn compute_graph_search(
    snap: &WorkspaceGraphSnapshot,
    query: &str,
    scope: &str,
    limit: usize,
    include_tests: bool,
) -> GraphSearchResponse {
    let full_lower = query.to_ascii_lowercase();
    let tokens = tokenize_query(query);
    if tokens.is_empty() {
        return GraphSearchResponse {
            query: query.to_string(),
            scope: scope.to_string(),
            total_matches: 0,
            results: Vec::new(),
        };
    }

    let mut ranked: Vec<(u32, SearchResultItem)> = Vec::new();

    if scope == "all" || scope == "concept" {
        for (c_iri, concept) in &snap.concepts {
            let (mod_count, ent_count) = snap
                .concept_member_counts
                .get(c_iri)
                .copied()
                .unwrap_or((0, 0));
            let (summary, summary_source) =
                resolve_concept_summary(snap, c_iri, mod_count, ent_count);
            let alt_refs: Vec<&str> = concept.alt_labels.iter().map(String::as_str).collect();
            let mut rich = Vec::new();
            if let Some(ref d) = concept.definition {
                rich.push(d.as_str());
            }
            let primary_names = [concept.pref_label.as_str(), c_iri.as_str()];
            let exact_names = [concept.pref_label.as_str()];
            let synth_ref = if summary_source.as_deref() == Some("synthesized") {
                summary.as_deref()
            } else {
                None
            };
            if let Some((score, reason)) = score_search_candidate(
                &full_lower,
                &tokens,
                &SearchHaystack {
                    exact_names: &exact_names,
                    primary_names: &primary_names,
                    alt_labels: &alt_refs,
                    contract_keys: &[],
                    repo_path: None,
                    rich_descriptions: &rich,
                    synth_summary: synth_ref,
                },
            ) {
                let parent_concept = concept
                    .broader_iris
                    .iter()
                    .find(|b| snap.concepts.contains_key(*b))
                    .and_then(|b| {
                        snap.concepts
                            .get(b)
                            .map(|pc| (b.clone(), pc.pref_label.clone()))
                    });
                ranked.push((
                    score,
                    SearchResultItem {
                        id: c_iri.clone(),
                        kind: "domain_concept".to_string(),
                        entity_kind: None,
                        display_name: concept.pref_label.clone(),
                        label: concept.pref_label.clone(),
                        summary,
                        summary_source,
                        repo_path: None,
                        navigation_level: 1,
                        parent_concept_iri: parent_concept.as_ref().map(|(i, _)| i.clone()),
                        parent_concept_label: parent_concept.map(|(_, l)| l),
                        parent_module_iri: None,
                        parent_module_label: None,
                        badges: ordered_badges(snap.concept_badges.get(c_iri)),
                        match_reason: reason.to_string(),
                    },
                ));
            }
        }
    }

    for (ent_iri, ent) in &snap.entities {
        let is_module = ent.entity_kind == "Module";
        if scope == "concept" {
            continue;
        }
        if scope == "module" && !is_module {
            continue;
        }
        if scope == "symbol" && is_module {
            continue;
        }
        if !include_tests && is_excluded_test_entity(snap, ent_iri, ent) {
            continue;
        }

        let kind_slug = match ent.entity_kind.as_str() {
            "Endpoint" => "endpoint",
            "TypeDefinition" => "type_definition",
            "DataStore" => "data_store",
            "Callable" => "callable",
            "Module" => "module",
            _ => "code_entity",
        };
        let label = if is_module {
            ent.repo_path.as_str()
        } else {
            ent.qualified_name.as_str()
        };
        let display_name = humanize_display_name(
            kind_slug,
            Some(&ent.entity_kind),
            label,
            Some(&ent.repo_path),
        );
        let contract_refs: Vec<&str> = ent.contract_keys.iter().map(String::as_str).collect();
        let mut rich: Vec<&str> = Vec::new();
        let mut has_non_synth_summary = false;
        if let Some(ref doc) = ent.doc_summary {
            if !doc.trim().is_empty() {
                has_non_synth_summary = true;
            }
            rich.push(doc.as_str());
        }
        if let Some(bl) = snap.bindings_by_entity.get(ent_iri) {
            for b in bl {
                if let Some(ref rat) = b.rationale {
                    if !rat.trim().is_empty() {
                        has_non_synth_summary = true;
                    }
                    rich.push(rat.as_str());
                }
            }
        }
        let exact_names = [label, display_name.as_str()];
        let primary_names = [label, display_name.as_str()];
        let mut cached_summary: Option<(Option<String>, Option<String>)> = None;
        let matched = score_search_candidate(
            &full_lower,
            &tokens,
            &SearchHaystack {
                exact_names: &exact_names,
                primary_names: &primary_names,
                alt_labels: &[],
                contract_keys: &contract_refs,
                repo_path: Some(&ent.repo_path),
                rich_descriptions: &rich,
                synth_summary: None,
            },
        )
        .or_else(|| {
            if has_non_synth_summary {
                return None;
            }
            let resolved = resolve_entity_summary(snap, ent);
            let res = score_search_candidate(
                &full_lower,
                &tokens,
                &SearchHaystack {
                    exact_names: &exact_names,
                    primary_names: &primary_names,
                    alt_labels: &[],
                    contract_keys: &contract_refs,
                    repo_path: Some(&ent.repo_path),
                    rich_descriptions: &rich,
                    synth_summary: resolved.0.as_deref(),
                },
            );
            cached_summary = Some(resolved);
            res
        });
        if let Some((score, reason)) = matched {
            let (summary, summary_source) =
                cached_summary.unwrap_or_else(|| resolve_entity_summary(snap, ent));
            let parent_concept =
                primary_concept_for_entity(snap, ent_iri, ent.enclosing_module.as_deref());
            let (parent_mod_iri, parent_mod_label) = if !is_module {
                match ent.enclosing_module.as_ref() {
                    Some(m_iri) => {
                        let m_label = snap
                            .entities
                            .get(m_iri)
                            .map(|m| {
                                humanize_display_name(
                                    "module",
                                    Some("Module"),
                                    &m.repo_path,
                                    Some(&m.repo_path),
                                )
                            })
                            .unwrap_or_else(|| m_iri.clone());
                        (Some(m_iri.clone()), Some(m_label))
                    }
                    None => (None, None),
                }
            } else {
                (None, None)
            };
            let badges = if is_module {
                ordered_badges(snap.module_badges.get(ent_iri))
            } else {
                ordered_badges(snap.entity_badges.get(ent_iri))
            };
            ranked.push((
                score,
                SearchResultItem {
                    id: ent_iri.clone(),
                    kind: kind_slug.to_string(),
                    entity_kind: Some(ent.entity_kind.clone()),
                    display_name,
                    label: label.to_string(),
                    summary,
                    summary_source,
                    repo_path: Some(ent.repo_path.clone()),
                    navigation_level: if is_module { 2 } else { 3 },
                    parent_concept_iri: parent_concept.as_ref().map(|(i, _)| i.clone()),
                    parent_concept_label: parent_concept.map(|(_, l)| l),
                    parent_module_iri: parent_mod_iri,
                    parent_module_label: parent_mod_label,
                    badges,
                    match_reason: reason.to_string(),
                },
            ));
        }
    }

    ranked.sort_by(|(sa, a), (sb, b)| {
        sb.cmp(sa)
            .then_with(|| a.navigation_level.cmp(&b.navigation_level))
            .then_with(|| a.display_name.cmp(&b.display_name))
            .then_with(|| a.id.cmp(&b.id))
    });

    let total_matches = ranked.len();
    let results: Vec<SearchResultItem> = ranked
        .into_iter()
        .take(limit)
        .map(|(_, item)| item)
        .collect();

    GraphSearchResponse {
        query: query.to_string(),
        scope: scope.to_string(),
        total_matches,
        results,
    }
}

struct ResolvedTarget {
    focal_iri: String,
    focal_label: String,
    focal_kind: String,
    seed_entities: BTreeSet<String>,
    allow_modules: bool,
}

fn resolve_graph_target(
    snap: &WorkspaceGraphSnapshot,
    raw: &str,
) -> Result<ResolvedTarget, String> {
    // 1. SKOS DomainConcept (exact IRI or slug)
    let concept_cand = if snap.concepts.contains_key(raw) {
        Some(raw.to_string())
    } else if !raw.contains('/') && !raw.contains('#') && !raw.starts_with("urn:") {
        let slug = domain_concept_iri(raw).as_str().to_string();
        snap.concepts.contains_key(&slug).then_some(slug)
    } else {
        None
    };

    if let Some(c_iri) = concept_cand
        && let Some(concept) = snap.concepts.get(&c_iri)
    {
        let mut seeds = BTreeSet::new();
        if let Some(subtree) = snap.concept_descendants.get(&c_iri) {
            for sub_c in subtree {
                if let Some(bound) = snap.entities_by_concept.get(sub_c) {
                    for ent_iri in bound {
                        if snap
                            .entities
                            .get(ent_iri)
                            .is_some_and(|e| e.entity_kind != "Module")
                        {
                            seeds.insert(ent_iri.clone());
                        }
                    }
                }
            }
        }
        return Ok(ResolvedTarget {
            focal_iri: c_iri,
            focal_label: concept.pref_label.clone(),
            focal_kind: "domain_concept".to_string(),
            seed_entities: seeds,
            allow_modules: false,
        });
    }

    // 2. Direct entity or external symbol
    let direct_ent = if snap.entities.contains_key(raw) {
        Some(raw.to_string())
    } else if let Some((path, sym)) = raw.split_once('#') {
        let cand = code_entity_iri(path, sym).as_str().to_string();
        snap.entities.contains_key(&cand).then_some(cand)
    } else {
        let mod_cand = module_iri(raw).as_str().to_string();
        snap.entities.contains_key(&mod_cand).then_some(mod_cand)
    };

    if let Some(ent_iri) = direct_ent
        && let Some(ent) = snap.entities.get(&ent_iri)
    {
        if ent.entity_kind == "Module" {
            let children: BTreeSet<String> = snap
                .module_children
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
            return Ok(ResolvedTarget {
                focal_label: humanize_display_name(
                    "module",
                    Some("Module"),
                    &ent.repo_path,
                    Some(&ent.repo_path),
                ),
                focal_iri: ent_iri,
                focal_kind: "module".to_string(),
                seed_entities: seeds,
                allow_modules,
            });
        }
        let kind_slug = match ent.entity_kind.as_str() {
            "Endpoint" => "endpoint",
            "TypeDefinition" => "type_definition",
            "DataStore" => "data_store",
            "Callable" => "callable",
            _ => "code_entity",
        };
        return Ok(ResolvedTarget {
            focal_label: humanize_display_name(
                kind_slug,
                Some(&ent.entity_kind),
                &ent.qualified_name,
                Some(&ent.repo_path),
            ),
            focal_iri: ent_iri.clone(),
            focal_kind: kind_slug.to_string(),
            seed_entities: BTreeSet::from([ent_iri]),
            allow_modules: false,
        });
    }

    if let Some(ext) = snap.external_symbols.get(raw) {
        let label = match &ext.qualified_name {
            Some(sym) => format!("{}:{}#{sym}", ext.ecosystem, ext.package_name),
            None => format!("{}:{}", ext.ecosystem, ext.package_name),
        };
        return Ok(ResolvedTarget {
            focal_iri: raw.to_string(),
            focal_label: label,
            focal_kind: "external_symbol".to_string(),
            seed_entities: BTreeSet::from([raw.to_string()]),
            allow_modules: false,
        });
    }

    Err(format!(
        "target '{raw}' did not match any DomainConcept, CodeEntity, Module, or ExternalSymbol"
    ))
}

fn edge_verb_label(
    snap: &WorkspaceGraphSnapshot,
    kind: &str,
    target_iri: &str,
    contract_keys: &[String],
) -> String {
    match kind {
        "calls" => "calls".to_string(),
        "communicates_via" => {
            if !contract_keys.is_empty() {
                format!("connects via {}", contract_keys.join(", "))
            } else if let Some(target_ent) = snap.entities.get(target_iri)
                && target_ent.entity_kind == "DataStore"
            {
                format!("reads/writes {}", target_ent.qualified_name)
            } else {
                "connects via API/DB".to_string()
            }
        }
        _ => {
            if let Some(target_ent) = snap.entities.get(target_iri)
                && target_ent.entity_kind == "DataStore"
            {
                format!("reads/writes {}", target_ent.qualified_name)
            } else {
                "uses".to_string()
            }
        }
    }
}

fn allow_flow_edge(
    snap: &WorkspaceGraphSnapshot,
    allow_modules: bool,
    src: &str,
    dst: &str,
) -> bool {
    allow_modules || (!snap.modules.contains(src) && !snap.modules.contains(dst))
}

fn norm_struct_kind(kind: &str) -> &'static str {
    if kind == "calls" {
        "calls"
    } else {
        "depends_on"
    }
}

fn compute_flow_graph(
    snap: &WorkspaceGraphSnapshot,
    iri: &str,
    direction: &str,
    depth: usize,
    include_heuristic: bool,
) -> Result<FlowGraphResponse, String> {
    let target = resolve_graph_target(snap, iri)?;

    let mut distances: BTreeMap<String, i32> = BTreeMap::new();
    let mut via_verbs: BTreeMap<String, String> = BTreeMap::new();

    for seed in &target.seed_entities {
        distances.insert(seed.clone(), 0);
    }

    let note_distance = |distances: &mut BTreeMap<String, i32>,
                         via_verbs: &mut BTreeMap<String, String>,
                         node_id: &str,
                         dist: i32,
                         verb: String|
     -> bool {
        match distances.get(node_id).copied() {
            None => {
                distances.insert(node_id.to_string(), dist);
                via_verbs.insert(node_id.to_string(), verb);
                true
            }
            Some(existing) if dist.abs() < existing.abs() => {
                distances.insert(node_id.to_string(), dist);
                via_verbs.insert(node_id.to_string(), verb);
                true
            }
            _ => false,
        }
    };

    if direction == "upstream" || direction == "both" {
        let mut seen = target.seed_entities.clone();
        let mut queue: VecDeque<(String, usize)> = target
            .seed_entities
            .iter()
            .map(|s| (s.clone(), 0usize))
            .collect();
        while let Some((curr, d)) = queue.pop_front() {
            if d >= depth {
                continue;
            }
            if let Some(idxs) = snap.inbound_struct_adj.get(&curr) {
                for &i in idxs {
                    let rel = &snap.structural_edges[i];
                    if allow_flow_edge(snap, target.allow_modules, &rel.source_iri, &rel.target_iri)
                        && seen.insert(rel.source_iri.clone())
                    {
                        let verb = edge_verb_label(
                            snap,
                            norm_struct_kind(&rel.kind),
                            &rel.target_iri,
                            &[],
                        );
                        note_distance(
                            &mut distances,
                            &mut via_verbs,
                            &rel.source_iri,
                            -((d + 1) as i32),
                            verb,
                        );
                        queue.push_back((rel.source_iri.clone(), d + 1));
                    }
                }
            }
            if let Some(idxs) = snap.inbound_contract_adj.get(&curr) {
                for &i in idxs {
                    let ce = &snap.contract_edges[i];
                    if allow_flow_edge(snap, target.allow_modules, &ce.source_iri, &ce.target_iri)
                        && seen.insert(ce.source_iri.clone())
                    {
                        let verb = edge_verb_label(
                            snap,
                            "communicates_via",
                            &ce.target_iri,
                            &ce.contract_keys,
                        );
                        note_distance(
                            &mut distances,
                            &mut via_verbs,
                            &ce.source_iri,
                            -((d + 1) as i32),
                            verb,
                        );
                        queue.push_back((ce.source_iri.clone(), d + 1));
                    }
                }
            }
        }
    }

    if direction == "downstream" || direction == "both" {
        let mut seen = target.seed_entities.clone();
        let mut queue: VecDeque<(String, usize)> = target
            .seed_entities
            .iter()
            .map(|s| (s.clone(), 0usize))
            .collect();
        while let Some((curr, d)) = queue.pop_front() {
            if d >= depth {
                continue;
            }
            if let Some(idxs) = snap.outbound_struct_adj.get(&curr) {
                for &i in idxs {
                    let rel = &snap.structural_edges[i];
                    if allow_flow_edge(snap, target.allow_modules, &rel.source_iri, &rel.target_iri)
                        && seen.insert(rel.target_iri.clone())
                    {
                        let verb = edge_verb_label(
                            snap,
                            norm_struct_kind(&rel.kind),
                            &rel.target_iri,
                            &[],
                        );
                        note_distance(
                            &mut distances,
                            &mut via_verbs,
                            &rel.target_iri,
                            (d + 1) as i32,
                            verb,
                        );
                        queue.push_back((rel.target_iri.clone(), d + 1));
                    }
                }
            }
            if let Some(idxs) = snap.outbound_contract_adj.get(&curr) {
                for &i in idxs {
                    let ce = &snap.contract_edges[i];
                    if allow_flow_edge(snap, target.allow_modules, &ce.source_iri, &ce.target_iri)
                        && seen.insert(ce.target_iri.clone())
                    {
                        let verb = edge_verb_label(
                            snap,
                            "communicates_via",
                            &ce.target_iri,
                            &ce.contract_keys,
                        );
                        note_distance(
                            &mut distances,
                            &mut via_verbs,
                            &ce.target_iri,
                            (d + 1) as i32,
                            verb,
                        );
                        queue.push_back((ce.target_iri.clone(), d + 1));
                    }
                }
            }
        }
    }

    let mut flow_nodes: Vec<FlowNode> = Vec::new();
    for (node_id, &step_distance) in &distances {
        let node = if let Some(ent) = snap.entities.get(node_id) {
            build_entity_hierarchy_node(snap, ent, step_distance == 0)
        } else if let Some(ext) = snap.external_symbols.get(node_id) {
            build_external_symbol_hierarchy_node(node_id, ext)
        } else {
            continue;
        };
        flow_nodes.push(FlowNode {
            node,
            step_distance,
        });
    }

    let node_ids: BTreeSet<String> = flow_nodes.iter().map(|n| n.node.id.clone()).collect();
    let mut flow_edges: Vec<FlowEdge> = Vec::new();
    for src in &node_ids {
        if let Some(idxs) = snap.outbound_struct_adj.get(src) {
            for &i in idxs {
                let rel = &snap.structural_edges[i];
                if allow_flow_edge(snap, target.allow_modules, &rel.source_iri, &rel.target_iri)
                    && node_ids.contains(&rel.target_iri)
                {
                    let kind = norm_struct_kind(&rel.kind);
                    let verb_label = edge_verb_label(snap, kind, &rel.target_iri, &[]);
                    let edge_id = format!(
                        "edge:{kind}:{}:{}->{}",
                        rel.confidence, rel.source_iri, rel.target_iri
                    );
                    flow_edges.push(FlowEdge {
                        edge: HierarchyEdge {
                            id: edge_id,
                            source: rel.source_iri.clone(),
                            target: rel.target_iri.clone(),
                            kind: kind.to_string(),
                            confidence: rel.confidence.clone(),
                            weight: 1,
                            contract_keys: Vec::new(),
                        },
                        verb_label,
                    });
                }
            }
        }
        if let Some(idxs) = snap.outbound_contract_adj.get(src) {
            for &i in idxs {
                let ce = &snap.contract_edges[i];
                if allow_flow_edge(snap, target.allow_modules, &ce.source_iri, &ce.target_iri)
                    && node_ids.contains(&ce.target_iri)
                {
                    let verb_label = edge_verb_label(
                        snap,
                        "communicates_via",
                        &ce.target_iri,
                        &ce.contract_keys,
                    );
                    let edge_id =
                        format!("edge:communicates_via:{}->{}", ce.source_iri, ce.target_iri);
                    flow_edges.push(FlowEdge {
                        edge: HierarchyEdge {
                            id: edge_id,
                            source: ce.source_iri.clone(),
                            target: ce.target_iri.clone(),
                            kind: "communicates_via".to_string(),
                            confidence: "resolved".to_string(),
                            weight: 1,
                            contract_keys: ce.contract_keys.clone(),
                        },
                        verb_label,
                    });
                }
            }
        }
    }

    // Deduplicate deterministically and enforce strict `< 150` visible-item cap.
    flow_nodes.sort_by(|a, b| a.node.id.cmp(&b.node.id));
    flow_nodes.dedup_by(|a, b| a.node.id == b.node.id);
    flow_edges.sort_by(|a, b| a.edge.id.cmp(&b.edge.id));
    flow_edges.dedup_by(|a, b| a.edge.id == b.edge.id);

    let total_nodes = flow_nodes.len();
    let total_edges = flow_edges.len();
    let (kept_nodes, kept_edges, truncated, hidden_node_count, hidden_edge_count) =
        if total_nodes + total_edges <= MAX_VISIBLE_ITEMS {
            (flow_nodes, flow_edges, false, 0, 0)
        } else {
            let mut degree: BTreeMap<String, usize> = BTreeMap::new();
            for e in &flow_edges {
                *degree.entry(e.edge.source.clone()).or_default() += 1;
                *degree.entry(e.edge.target.clone()).or_default() += 1;
            }
            flow_nodes.sort_by(|a, b| {
                a.step_distance
                    .abs()
                    .cmp(&b.step_distance.abs())
                    .then_with(|| {
                        degree
                            .get(&b.node.id)
                            .unwrap_or(&0)
                            .cmp(degree.get(&a.node.id).unwrap_or(&0))
                    })
                    .then_with(|| a.node.id.cmp(&b.node.id))
            });
            let node_cap = MAX_FLOW_VISIBLE_NODES.min(flow_nodes.len());
            let mut kn: Vec<FlowNode> = flow_nodes.into_iter().take(node_cap).collect();
            kn.sort_by(|a, b| a.node.id.cmp(&b.node.id));
            let kept_ids: BTreeSet<String> = kn.iter().map(|n| n.node.id.clone()).collect();
            let mut inc_edges: Vec<FlowEdge> = flow_edges
                .into_iter()
                .filter(|e| kept_ids.contains(&e.edge.source) && kept_ids.contains(&e.edge.target))
                .collect();
            inc_edges.sort_by(|a, b| {
                let tier = |fe: &FlowEdge| match fe.edge.kind.as_str() {
                    "communicates_via" => 3u8,
                    _ if fe.edge.confidence == "resolved" => 2,
                    _ => 1,
                };
                tier(b)
                    .cmp(&tier(a))
                    .then_with(|| a.edge.id.cmp(&b.edge.id))
            });
            let max_edges = MAX_VISIBLE_ITEMS.saturating_sub(kn.len());
            let mut ke: Vec<FlowEdge> = inc_edges.into_iter().take(max_edges).collect();
            ke.sort_by(|a, b| a.edge.id.cmp(&b.edge.id));
            let hn = total_nodes.saturating_sub(kn.len());
            let he = total_edges.saturating_sub(ke.len());
            (kn, ke, true, hn, he)
        };

    let mut upstream_steps = Vec::new();
    let mut downstream_steps = Vec::new();
    for fn_item in &kept_nodes {
        let step = FlowStepSummary {
            node_id: fn_item.node.id.clone(),
            display_name: fn_item.node.display_name.clone(),
            kind: fn_item.node.kind.clone(),
            distance: fn_item.step_distance,
            summary: fn_item.node.summary.clone(),
            repo_path: fn_item.node.repo_path.clone(),
            via_verb: via_verbs.get(&fn_item.node.id).cloned(),
        };
        if fn_item.step_distance < 0 {
            upstream_steps.push(step);
        } else if fn_item.step_distance > 0 {
            downstream_steps.push(step);
        }
    }
    upstream_steps.sort_by(|a, b| {
        a.distance
            .abs()
            .cmp(&b.distance.abs())
            .then_with(|| a.display_name.cmp(&b.display_name))
            .then_with(|| a.node_id.cmp(&b.node_id))
    });
    downstream_steps.sort_by(|a, b| {
        a.distance
            .cmp(&b.distance)
            .then_with(|| a.display_name.cmp(&b.display_name))
            .then_with(|| a.node_id.cmp(&b.node_id))
    });

    let total_visible_items = kept_nodes.len() + kept_edges.len();
    Ok(FlowGraphResponse {
        focal_iri: target.focal_iri,
        focal_label: target.focal_label,
        direction: direction.to_string(),
        depth,
        include_heuristic,
        total_visible_items,
        truncated,
        hidden_node_count,
        hidden_edge_count,
        nodes: kept_nodes,
        edges: kept_edges,
        upstream_steps,
        downstream_steps,
    })
}

pub(crate) fn load_worktree_invariants(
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

fn compute_impact_analysis(
    snap: &WorkspaceGraphSnapshot,
    all_invariants: &[ArchitecturalInvariantSummary],
    iri: &str,
    depth: usize,
) -> Result<ImpactAnalysisResponse, (StatusCode, String)> {
    let target = resolve_graph_target(snap, iri).map_err(|msg| (StatusCode::NOT_FOUND, msg))?;

    let mut caller_distances: BTreeMap<String, usize> = BTreeMap::new();
    let mut visited = target.seed_entities.clone();
    let mut queue: VecDeque<(String, usize)> = target
        .seed_entities
        .iter()
        .map(|s| (s.clone(), 0usize))
        .collect();

    while let Some((curr, d)) = queue.pop_front() {
        if d >= depth {
            continue;
        }
        if let Some(idxs) = snap.inbound_struct_adj.get(&curr) {
            for &i in idxs {
                let rel = &snap.structural_edges[i];
                if allow_flow_edge(snap, target.allow_modules, &rel.source_iri, &rel.target_iri)
                    && visited.insert(rel.source_iri.clone())
                {
                    caller_distances.insert(rel.source_iri.clone(), d + 1);
                    queue.push_back((rel.source_iri.clone(), d + 1));
                }
            }
        }
        if let Some(idxs) = snap.inbound_contract_adj.get(&curr) {
            for &i in idxs {
                let ce = &snap.contract_edges[i];
                if allow_flow_edge(snap, target.allow_modules, &ce.source_iri, &ce.target_iri)
                    && visited.insert(ce.source_iri.clone())
                {
                    caller_distances.insert(ce.source_iri.clone(), d + 1);
                    queue.push_back((ce.source_iri.clone(), d + 1));
                }
            }
        }
    }

    let direct_caller_ids: BTreeSet<String> = caller_distances
        .iter()
        .filter(|(_, d)| **d == 1)
        .map(|(id, _)| id.clone())
        .collect();

    let impacted_all: BTreeSet<String> = visited;
    let direct_caller_count = direct_caller_ids.len();
    let transitive_caller_count = caller_distances.len();

    let mut cap_counts: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut mod_counts: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut affected_endpoints: Vec<ImpactEntityRef> = Vec::new();
    let mut impacted_classes: BTreeSet<String> = BTreeSet::new();

    for ent_iri in &impacted_all {
        let Some(ent) = snap.entities.get(ent_iri) else {
            continue;
        };
        impacted_classes.insert(format!(
            "https://grafr.dev/ontology/core#{}",
            ent.entity_kind
        ));
        impacted_classes.insert("https://grafr.dev/ontology/core#CodeEntity".to_string());

        if let Some(bl) = snap.bindings_by_entity.get(ent_iri) {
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
            if let Some(bl) = snap.bindings_by_entity.get(m_iri) {
                for b in bl {
                    cap_counts
                        .entry(b.concept_iri.clone())
                        .or_default()
                        .insert(ent_iri.clone());
                }
            }
        }
        if ent.entity_kind == "Endpoint" {
            let (summary, _) = resolve_entity_summary(snap, ent);
            affected_endpoints.push(ImpactEntityRef {
                entity_iri: ent.iri.clone(),
                display_name: humanize_display_name(
                    "endpoint",
                    Some("Endpoint"),
                    &ent.qualified_name,
                    Some(&ent.repo_path),
                ),
                entity_kind: ent.entity_kind.clone(),
                repo_path: ent.repo_path.clone(),
                summary,
                contract_keys: ent.contract_keys.iter().cloned().collect(),
            });
        }
    }
    affected_endpoints.sort_by(|a, b| {
        a.display_name
            .cmp(&b.display_name)
            .then_with(|| a.entity_iri.cmp(&b.entity_iri))
    });

    let mut affected_capabilities: Vec<ImpactCapabilitySummary> = cap_counts
        .into_iter()
        .map(|(c_iri, ents)| {
            let rec = snap.concepts.get(&c_iri);
            ImpactCapabilitySummary {
                label: rec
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
            .then_with(|| a.label.cmp(&b.label))
    });

    let mut affected_modules: Vec<ImpactModuleSummary> = mod_counts
        .into_iter()
        .map(|(m_iri, ents)| {
            let repo_path = snap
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

    let mut direct_callers: Vec<ImpactEntityRef> = direct_caller_ids
        .iter()
        .filter_map(|id| snap.entities.get(id))
        .map(|ent| {
            let kind_slug = match ent.entity_kind.as_str() {
                "Endpoint" => "endpoint",
                "TypeDefinition" => "type_definition",
                "DataStore" => "data_store",
                "Callable" => "callable",
                "Module" => "module",
                _ => "code_entity",
            };
            let (summary, _) = resolve_entity_summary(snap, ent);
            ImpactEntityRef {
                entity_iri: ent.iri.clone(),
                display_name: humanize_display_name(
                    kind_slug,
                    Some(&ent.entity_kind),
                    if ent.entity_kind == "Module" {
                        &ent.repo_path
                    } else {
                        &ent.qualified_name
                    },
                    Some(&ent.repo_path),
                ),
                entity_kind: ent.entity_kind.clone(),
                repo_path: ent.repo_path.clone(),
                summary,
                contract_keys: ent.contract_keys.iter().cloned().collect(),
            }
        })
        .collect();
    direct_callers.sort_by(|a, b| {
        a.display_name
            .cmp(&b.display_name)
            .then_with(|| a.entity_iri.cmp(&b.entity_iri))
    });

    let applicable_invariants: Vec<ArchitecturalInvariantSummary> = all_invariants
        .iter()
        .filter(|inv| {
            inv.target_classes.is_empty()
                || inv
                    .target_classes
                    .iter()
                    .any(|tc| impacted_classes.contains(tc))
        })
        .cloned()
        .collect();

    let cap_n = affected_capabilities.len();
    let ep_n = affected_endpoints.len();
    let mod_n = affected_modules.len();

    let risk_level = if cap_n >= 3 || ep_n >= 2 || transitive_caller_count >= 8 {
        "high"
    } else if cap_n >= 2 || ep_n >= 1 || transitive_caller_count >= 3 {
        "medium"
    } else {
        "low"
    }
    .to_string();

    let risk_summary = format!(
        "Changing {} affects {} dependent {} across {} {}, {} API {}, and {} {}.",
        target.focal_label,
        transitive_caller_count,
        if transitive_caller_count == 1 {
            "caller"
        } else {
            "callers"
        },
        cap_n,
        if cap_n == 1 {
            "capability"
        } else {
            "capabilities"
        },
        ep_n,
        if ep_n == 1 { "endpoint" } else { "endpoints" },
        mod_n,
        if mod_n == 1 {
            "component"
        } else {
            "components"
        },
    );

    Ok(ImpactAnalysisResponse {
        target_iri: target.focal_iri,
        target_label: target.focal_label,
        target_kind: target.focal_kind,
        risk_level,
        risk_summary,
        direct_caller_count,
        transitive_caller_count,
        affected_capabilities,
        affected_endpoints,
        affected_modules,
        direct_callers,
        applicable_invariants,
    })
}

fn path_string_components(path: &Path) -> Result<Vec<String>, (StatusCode, String)> {
    let mut out = Vec::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str().to_string_lossy().into_owned()),
            Component::RootDir => out.push("/".to_string()),
            Component::Normal(n) => out.push(n.to_string_lossy().into_owned()),
            Component::CurDir => {}
            Component::ParentDir => out.push("..".to_string()),
        }
    }
    Ok(out)
}

fn load_entity_source(
    worktree_root: &Path,
    snap: &WorkspaceGraphSnapshot,
    iri: &str,
    context_lines: usize,
) -> Result<EntitySourceResponse, (StatusCode, String)> {
    let resolved_iri = if snap.entities.contains_key(iri) {
        iri.to_string()
    } else if let Some((path, sym)) = iri.split_once('#') {
        let cand = code_entity_iri(path, sym).as_str().to_string();
        if snap.entities.contains_key(&cand) {
            cand
        } else {
            return Err((
                StatusCode::NOT_FOUND,
                format!("entity '{iri}' was not found"),
            ));
        }
    } else {
        return Err((
            StatusCode::NOT_FOUND,
            format!("entity '{iri}' was not found"),
        ));
    };

    let ent = snap.entities.get(&resolved_iri).ok_or_else(|| {
        (
            StatusCode::NOT_FOUND,
            format!("entity '{iri}' was not found"),
        )
    })?;

    if ent.repo_path.trim().is_empty() {
        return Err((
            StatusCode::NOT_FOUND,
            format!("entity '{iri}' has no local repository path"),
        ));
    }

    let raw_rel = ent.repo_path.trim();
    if raw_rel.contains('\0')
        || raw_rel.starts_with('/')
        || raw_rel.starts_with('\\')
        || Path::new(raw_rel).is_absolute()
    {
        return Err((
            StatusCode::FORBIDDEN,
            "source path escapes repository root".to_string(),
        ));
    }

    let split_parts: Vec<&str> = raw_rel.split(['/', '\\']).collect();
    let norm_parts = normalize_lexical_components(false, &split_parts);
    if norm_parts.is_empty() || norm_parts.contains(&"..") {
        return Err((
            StatusCode::FORBIDDEN,
            "source path escapes repository root".to_string(),
        ));
    }

    let canonical_root = fs::canonicalize(worktree_root)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let mut joined = canonical_root.clone();
    for seg in &norm_parts {
        joined.push(seg);
    }

    let canonical_target = match fs::canonicalize(&joined) {
        Ok(p) => p,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err((
                StatusCode::NOT_FOUND,
                format!("source file '{}' not found", ent.repo_path),
            ));
        }
        Err(err) => return Err((StatusCode::INTERNAL_SERVER_ERROR, err.to_string())),
    };

    let root_comps = path_string_components(&canonical_root)?;
    let target_comps = path_string_components(&canonical_target)?;
    let root_refs: Vec<&str> = root_comps.iter().map(String::as_str).collect();
    let target_refs: Vec<&str> = target_comps.iter().map(String::as_str).collect();
    if !is_components_within_root(&target_refs, &root_refs) {
        return Err((
            StatusCode::FORBIDDEN,
            "source path escapes repository root via symlink".to_string(),
        ));
    }

    let content = fs::read_to_string(&canonical_target).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            (
                StatusCode::NOT_FOUND,
                format!("source file '{}' not found", ent.repo_path),
            )
        } else {
            (StatusCode::INTERNAL_SERVER_ERROR, err.to_string())
        }
    })?;

    let lines: Vec<&str> = content.lines().collect();
    if lines.is_empty() {
        return Ok(EntitySourceResponse {
            iri: resolved_iri,
            repo_path: ent.repo_path.clone(),
            language: ent.language.clone(),
            start_line: 1,
            end_line: 1,
            highlight_start_line: 1,
            highlight_end_line: 1,
            snippet: String::new(),
            truncated: false,
        });
    }

    let total_lines = lines.len();
    let (hl_start, hl_end) = if ent.start_line.is_none() && ent.entity_kind == "Module" {
        (1usize, total_lines.min(MAX_SOURCE_SNIPPET_LINES))
    } else {
        let s = ent.start_line.unwrap_or(1).max(1) as usize;
        let clamped_s = s.min(total_lines);
        let e = ent
            .end_line
            .unwrap_or(clamped_s as u32)
            .max(clamped_s as u32) as usize;
        (clamped_s, e.min(total_lines))
    };

    let mut slice_start = hl_start.saturating_sub(context_lines).max(1);
    let mut slice_end = (hl_end + context_lines).min(total_lines);
    let mut truncated = false;
    if slice_end.saturating_sub(slice_start) + 1 > MAX_SOURCE_SNIPPET_LINES {
        slice_end = slice_start + MAX_SOURCE_SNIPPET_LINES - 1;
        truncated = true;
    }
    if slice_start > slice_end {
        slice_start = slice_end;
    }

    let snippet = lines[slice_start - 1..slice_end].join("\n");

    Ok(EntitySourceResponse {
        iri: resolved_iri,
        repo_path: ent.repo_path.clone(),
        language: ent.language.clone(),
        start_line: slice_start as u32,
        end_line: slice_end as u32,
        highlight_start_line: hl_start as u32,
        highlight_end_line: hl_end as u32,
        snippet,
        truncated,
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FriendlyViolation {
    pub focus_node: String,
    pub display_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capability_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_line: Option<u32>,
    pub constraint_component: String,
    pub plain_message: String,
    pub remediation_hint: String,
}

pub(crate) fn translate_shacl_violations(
    snap: &WorkspaceGraphSnapshot,
    violations: &[ShaclViolation],
) -> Vec<FriendlyViolation> {
    violations
        .iter()
        .map(|v| translate_single_violation(snap, v))
        .collect()
}

pub(crate) fn translate_single_violation(
    snap: &WorkspaceGraphSnapshot,
    v: &ShaclViolation,
) -> FriendlyViolation {
    let focus = &v.focus_node;
    let (display_name, repo_path, start_line, capability_label) =
        if let Some(ent) = snap.entities.get(focus) {
            let kind_slug = match ent.entity_kind.as_str() {
                "Endpoint" => "endpoint",
                "TypeDefinition" => "type_definition",
                "DataStore" => "data_store",
                "Callable" => "callable",
                "Module" => "module",
                _ => "code_entity",
            };
            let raw_label = if ent.entity_kind == "Module" {
                ent.repo_path.as_str()
            } else {
                ent.qualified_name.as_str()
            };
            let disp = humanize_display_name(
                kind_slug,
                Some(&ent.entity_kind),
                raw_label,
                Some(&ent.repo_path),
            );
            let rp = (!ent.repo_path.is_empty()).then(|| ent.repo_path.clone());
            let cap = primary_concept_for_entity(snap, focus, ent.enclosing_module.as_deref())
                .map(|(_, l)| l);
            (disp, rp, ent.start_line, cap)
        } else if let Some(concept) = snap.concepts.get(focus) {
            (
                concept.pref_label.clone(),
                None,
                None,
                Some(concept.pref_label.clone()),
            )
        } else if let Some(rest) = focus.strip_prefix("urn:grafr:entity:") {
            let (path_part, sym_part) = match rest.split_once('#') {
                Some((p, s)) => (p, Some(s)),
                None => (rest, None),
            };
            let disp = sym_part
                .map(|s| humanize_display_name("callable", Some("Callable"), s, Some(path_part)))
                .unwrap_or_else(|| {
                    humanize_display_name("module", Some("Module"), path_part, Some(path_part))
                });
            let rp = (!path_part.is_empty()).then(|| path_part.to_string());
            let mod_iri = module_iri(path_part).as_str().to_string();
            let cap = primary_concept_for_entity(snap, focus, Some(&mod_iri)).map(|(_, l)| l);
            (disp, rp, None, cap)
        } else {
            (humanize_iri(focus), None, None, None)
        };

    let sanitized_msg = replace_grafr_iris_with_labels(snap, &v.message);
    let shape_lower = v
        .source_shape
        .as_deref()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let msg_lower = v.message.to_ascii_lowercase();
    let comp_lower = v.constraint_component.to_ascii_lowercase();

    let (plain_message, remediation_hint) = if shape_lower.contains("circular")
        || msg_lower.contains("circular")
    {
        (
            format!(
                "{display_name} is part of a circular dependency between components: {sanitized_msg}"
            ),
            format!(
                "Break the dependency cycle involving {display_name} by extracting shared logic into a separate component or inverting one dependency."
            ),
        )
    } else if shape_lower.contains("forbiddependency") || msg_lower.contains("forbidden dependency")
    {
        (
            format!("{display_name} violates a layer boundary rule: {sanitized_msg}"),
            if let Some(ref rp) = repo_path {
                format!(
                    "Remove the forbidden import or call in `{rp}`, or route it through an allowed interface."
                )
            } else {
                format!(
                    "Remove the forbidden dependency from {display_name} or move the shared logic to an allowed layer."
                )
            },
        )
    } else if shape_lower.contains("publicendpointcuratedconcept")
        || msg_lower.contains("curated")
        || msg_lower.contains("boundconcept")
    {
        (
            format!(
                "Public API endpoint {display_name} is not linked to a verified Business Capability yet."
            ),
            format!(
                "Open Capability Map (Semantic & Curation) and confirm or bind {display_name} to a verified Business Capability."
            ),
        )
    } else if comp_lower.contains("mincount") {
        (
            format!(
                "{display_name} is missing a required architectural attribute or link ({sanitized_msg})."
            ),
            format!(
                "Provide the missing property or link on {display_name} and re-run verification."
            ),
        )
    } else {
        (
            sanitized_msg,
            if let Some(ref rp) = repo_path {
                format!(
                    "Inspect {display_name} in `{rp}` via Code Peek and update the code or rule to resolve this violation."
                )
            } else {
                format!(
                    "Review {display_name} and adjust the code or architectural rule to resolve this check."
                )
            },
        )
    };

    FriendlyViolation {
        focus_node: focus.clone(),
        display_name,
        capability_label,
        repo_path,
        start_line,
        constraint_component: v.constraint_component.clone(),
        plain_message,
        remediation_hint,
    }
}

fn replace_grafr_iris_with_labels(snap: &WorkspaceGraphSnapshot, raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(idx) = rest.find("urn:grafr:") {
        out.push_str(&rest[..idx]);
        let after = &rest[idx..];
        let end = after
            .find(|c: char| c.is_whitespace() || matches!(c, '\'' | '"' | '>' | ')' | ',' | ';'))
            .unwrap_or(after.len());
        let urn = &after[..end];
        let replacement = if let Some(ent) = snap.entities.get(urn) {
            if ent.entity_kind == "Module" {
                ent.repo_path.clone()
            } else {
                format!("{} ({})", ent.qualified_name, ent.repo_path)
            }
        } else if let Some(concept) = snap.concepts.get(urn) {
            concept.pref_label.clone()
        } else {
            humanize_iri(urn)
        };
        out.push_str(&replacement);
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}

#[derive(Debug, Default, Deserialize)]
pub struct GraphDiffQueryParams {
    #[serde(default)]
    pub baseline: Option<String>,
    #[serde(default)]
    pub include_heuristic: bool,
}

pub async fn get_graph_diff(
    State(state): State<ServerState>,
    Query(params): Query<GraphDiffQueryParams>,
) -> Response {
    if let Some(ref b) = params.baseline {
        let trimmed = b.trim();
        if !trimmed.is_empty() && trimmed != "HEAD" {
            return bad_request(&format!(
                "GET /api/v1/graph/diff locks baseline to \"HEAD\"; non-HEAD baseline '{trimmed}' is forbidden"
            ));
        }
    }

    let baseline = params.baseline.clone();
    let include_heuristic = params.include_heuristic;
    let handle = state.handle.clone();

    let res = tokio::task::spawn_blocking(move || {
        let root = handle.worktree_root().to_path_buf();
        let indexer = Arc::clone(handle.indexer());
        handle.with_store(false, |store| {
            store.reload_canonical_graphs().map_err(|e| e.to_string())?;
            indexer.index_worktree(&root, store)?;
            get_architecture_diff_in_store(&root, store, baseline.as_deref(), include_heuristic)
        })
    })
    .await;

    match res {
        Ok(Ok(report)) => (StatusCode::OK, Json(report)).into_response(),
        Ok(Err(msg)) => bad_request(&msg),
        Err(join_err) => internal_error(&join_err.to_string()),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnrichedNeighborhoodEntity {
    #[serde(flatten)]
    pub summary: ContextEntitySummary,
    pub linked_test_count: usize,
    pub badges: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnrichedNeighborhoodResponse {
    pub iri: String,
    pub resolved_target_kind: String,
    pub hops: usize,
    pub include_heuristic: bool,
    pub seed_entities: Vec<String>,
    pub entities: Vec<EnrichedNeighborhoodEntity>,
    pub external_symbols: Vec<ContextExternalSymbolSummary>,
    pub relations: Vec<ContextRelationSummary>,
    pub contract_links: Vec<ContextContractLink>,
    pub inbound_callers: Vec<AffectedCallerSummary>,
    pub domain_concepts: Vec<DomainConceptDetail>,
    pub active_change_operations: Vec<EvaluatedPlanOperation>,
    pub shacl_violations: Vec<ShaclViolation>,
    pub friendly_violations: Vec<FriendlyViolation>,
    pub linked_test_count: usize,
    pub badges_by_iri: BTreeMap<String, Vec<String>>,
}

pub async fn get_enriched_neighborhood(
    State(state): State<ServerState>,
    Query(params): Query<NeighborhoodQueryParams>,
) -> Response {
    let target = params.iri.trim().to_string();
    if target.is_empty() {
        return bad_request("`iri` query parameter must not be empty");
    }
    let hops = params.hops.min(3);
    let include_heuristic = params.include_heuristic;
    let handle = state.handle.clone();
    let cache = Arc::clone(&state.snapshot_cache);

    let res = tokio::task::spawn_blocking(move || {
        let snap = cache.get_or_load(&handle, include_heuristic)?;
        build_enriched_neighborhood_from_snapshot(&snap, &target, hops, include_heuristic)
    })
    .await;

    match res {
        Ok(Ok(report)) => (StatusCode::OK, Json(report)).into_response(),
        Ok(Err(msg)) => {
            if msg.contains("did not match any") {
                not_found(&msg)
            } else {
                bad_request(&msg)
            }
        }
        Err(join_err) => internal_error(&join_err.to_string()),
    }
}

fn build_enriched_neighborhood_from_snapshot(
    snap: &WorkspaceGraphSnapshot,
    target: &str,
    hops: usize,
    include_heuristic: bool,
) -> Result<EnrichedNeighborhoodResponse, String> {
    let trimmed_target = target.trim();
    if trimmed_target.is_empty() {
        return Err("`target` must not be empty".to_string());
    }

    let candidate_concept_iri = if trimmed_target.starts_with("urn:grafr:concept:") {
        Some(trimmed_target.to_string())
    } else if !trimmed_target.contains('/')
        && !trimmed_target.contains('#')
        && !trimmed_target.starts_with("urn:")
    {
        let slug_iri = domain_concept_iri(trimmed_target).as_str().to_string();
        snap.concepts.contains_key(&slug_iri).then_some(slug_iri)
    } else {
        None
    };

    let (resolved_target_kind, mut seed_entities, seed_concept_iri, target_iri_for_tests) =
        if let Some(c_iri) = candidate_concept_iri
            && snap.concepts.contains_key(&c_iri)
        {
            let mut seeds = BTreeSet::new();
            if let Some(bound) = snap.entities_by_concept.get(&c_iri) {
                for ent in bound {
                    if snap.entities.contains_key(ent) {
                        seeds.insert(ent.clone());
                    }
                }
            }
            if let Some(children) = snap.concept_children.get(&c_iri) {
                for child_iri in children {
                    if let Some(bound) = snap.entities_by_concept.get(child_iri) {
                        for ent in bound {
                            if snap.entities.contains_key(ent) {
                                seeds.insert(ent.clone());
                            }
                        }
                    }
                }
            }
            (
                "domain_concept".to_string(),
                seeds.into_iter().collect::<Vec<_>>(),
                Some(c_iri.clone()),
                c_iri,
            )
        } else {
            let direct_entity = if snap.entities.contains_key(trimmed_target)
                || snap.external_symbols.contains_key(trimmed_target)
            {
                Some(trimmed_target.to_string())
            } else if let Some((p, sym)) = trimmed_target.split_once('#') {
                let candidate = code_entity_iri(p, sym).as_str().to_string();
                snap.entities.contains_key(&candidate).then_some(candidate)
            } else {
                None
            };

            if let Some(ent_iri) = direct_entity {
                let mut seeds = vec![ent_iri.clone()];
                if let Some(children) = snap.module_children.get(&ent_iri) {
                    for child in children {
                        if !seeds.contains(child) {
                            seeds.push(child.clone());
                        }
                    }
                }
                ("code_entity".to_string(), seeds, None, ent_iri)
            } else {
                let norm_path = normalize_repo_path(trimmed_target);
                let dir_prefix = format!("{norm_path}/");
                let path_matches: Vec<String> = snap
                    .entities
                    .values()
                    .filter(|e| e.repo_path == norm_path || e.repo_path.starts_with(&dir_prefix))
                    .map(|e| e.iri.clone())
                    .collect();

                if path_matches.is_empty() {
                    return Err(format!(
                        "target '{trimmed_target}' did not match any DomainConcept, CodeEntity, or repository path"
                    ));
                }
                let mod_cand = module_iri(&norm_path).as_str().to_string();
                ("repo_path".to_string(), path_matches, None, mod_cand)
            }
        };

    seed_entities.sort();
    seed_entities.dedup();
    let seed_set: BTreeSet<String> = seed_entities.iter().cloned().collect();

    let mut visited: BTreeSet<String> = seed_set.clone();
    let mut queue: VecDeque<(String, usize)> =
        seed_entities.iter().map(|s| (s.clone(), 0usize)).collect();

    while let Some((curr, depth)) = queue.pop_front() {
        if depth >= hops {
            continue;
        }
        if let Some(idxs) = snap.outbound_struct_adj.get(&curr) {
            for &i in idxs {
                let next = &snap.structural_edges[i].target_iri;
                if visited.insert(next.clone()) {
                    queue.push_back((next.clone(), depth + 1));
                }
            }
        }
        if let Some(idxs) = snap.inbound_struct_adj.get(&curr) {
            for &i in idxs {
                let next = &snap.structural_edges[i].source_iri;
                if visited.insert(next.clone()) {
                    queue.push_back((next.clone(), depth + 1));
                }
            }
        }
        if let Some(idxs) = snap.outbound_contract_adj.get(&curr) {
            for &i in idxs {
                let next = &snap.contract_edges[i].target_iri;
                if visited.insert(next.clone()) {
                    queue.push_back((next.clone(), depth + 1));
                }
            }
        }
        if let Some(idxs) = snap.inbound_contract_adj.get(&curr) {
            for &i in idxs {
                let next = &snap.contract_edges[i].source_iri;
                if visited.insert(next.clone()) {
                    queue.push_back((next.clone(), depth + 1));
                }
            }
        }
    }

    let mut neighborhood_iris = BTreeSet::new();
    let mut badges_by_iri = BTreeMap::new();
    let mut entities = Vec::new();
    let mut referenced_concepts = BTreeSet::new();
    if let Some(c_iri) = seed_concept_iri {
        referenced_concepts.insert(c_iri);
    }

    for iri in &visited {
        let Some(raw_ent) = snap.entities.get(iri) else {
            continue;
        };
        let semantic_bindings: Vec<ContextBindingSummary> = snap
            .bindings_by_entity
            .get(iri)
            .map(|list| {
                list.iter()
                    .map(|b| {
                        referenced_concepts.insert(b.concept_iri.clone());
                        ContextBindingSummary {
                            binding_iri: b.binding_iri.clone(),
                            concept_iri: b.concept_iri.clone(),
                            concept_pref_label: snap
                                .concepts
                                .get(&b.concept_iri)
                                .map(|c| c.pref_label.clone()),
                            curation_state: b.curation_state.clone(),
                            drift_state: b.drift_state.clone(),
                            interface_fingerprint: b.interface_fingerprint.clone(),
                            attributed_to: b.attributed_to.clone(),
                            rationale: b.rationale.clone(),
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();

        let ent = ContextEntitySummary {
            entity_iri: raw_ent.iri.clone(),
            entity_kind: raw_ent.entity_kind.clone(),
            repo_path: raw_ent.repo_path.clone(),
            qualified_name: raw_ent.qualified_name.clone(),
            language: raw_ent.language.clone(),
            visibility: raw_ent.visibility.clone(),
            signature: raw_ent.signature.clone(),
            interface_fingerprint: raw_ent.interface_fingerprint.clone(),
            doc_summary: raw_ent.doc_summary.clone(),
            start_line: raw_ent.start_line,
            end_line: raw_ent.end_line,
            architectural_roles: raw_ent.roles.iter().cloned().collect(),
            contract_keys: raw_ent.contract_keys.iter().cloned().collect(),
            semantic_bindings,
        };

        neighborhood_iris.insert(ent.entity_iri.clone());
        if !ent.repo_path.is_empty() {
            neighborhood_iris.insert(module_iri(&ent.repo_path).as_str().to_string());
        }
        let badge_set = if ent.entity_kind == "Module" {
            snap.module_badges
                .get(&ent.entity_iri)
                .or_else(|| snap.entity_badges.get(&ent.entity_iri))
        } else {
            snap.entity_badges.get(&ent.entity_iri)
        };
        let badges = ordered_badges(badge_set);
        badges_by_iri.insert(ent.entity_iri.clone(), badges.clone());
        let linked_test_count = snap.linked_test_count_for_entity(&ent.entity_iri);
        entities.push(EnrichedNeighborhoodEntity {
            summary: ent,
            linked_test_count,
            badges,
        });
    }

    let mut external_symbols = Vec::new();
    for iri in &visited {
        if let Some(ext) = snap.external_symbols.get(iri) {
            neighborhood_iris.insert(iri.clone());
            external_symbols.push(ContextExternalSymbolSummary {
                symbol_iri: iri.clone(),
                ecosystem: ext.ecosystem.clone(),
                package_name: ext.package_name.clone(),
                qualified_name: ext.qualified_name.clone(),
            });
        }
    }

    let mut relations_set = BTreeSet::new();
    let mut contract_links_set = BTreeSet::new();
    for src in &visited {
        if let Some(idxs) = snap.outbound_struct_adj.get(src) {
            for &i in idxs {
                let r = &snap.structural_edges[i];
                if visited.contains(&r.target_iri) {
                    relations_set.insert(ContextRelationSummary {
                        source_iri: r.source_iri.clone(),
                        target_iri: r.target_iri.clone(),
                        relation_kind: r.kind.clone(),
                        resolution_confidence: r.confidence.clone(),
                    });
                }
            }
        }
        if let Some(idxs) = snap.outbound_contract_adj.get(src) {
            for &i in idxs {
                let c = &snap.contract_edges[i];
                if visited.contains(&c.target_iri) {
                    contract_links_set.insert(ContextContractLink {
                        source_iri: c.source_iri.clone(),
                        target_iri: c.target_iri.clone(),
                        shared_contract_keys: c.contract_keys.clone(),
                    });
                }
            }
        }
    }
    let relations: Vec<ContextRelationSummary> = relations_set.into_iter().collect();
    let contract_links: Vec<ContextContractLink> = contract_links_set.into_iter().collect();

    let mut inbound_callers_set = BTreeSet::new();
    for dst in &seed_set {
        if let Some(idxs) = snap.inbound_struct_adj.get(dst) {
            for &i in idxs {
                let r = &snap.structural_edges[i];
                if r.source_iri != *dst
                    && let Some(ent) = snap.entities.get(&r.source_iri)
                {
                    inbound_callers_set.insert(AffectedCallerSummary {
                        entity_iri: ent.iri.clone(),
                        entity_kind: ent.entity_kind.clone(),
                        repo_path: ent.repo_path.clone(),
                        qualified_name: ent.qualified_name.clone(),
                        signature: ent.signature.clone(),
                        relation_kind: r.kind.clone(),
                        target_iri: dst.clone(),
                    });
                }
            }
        }
        if let Some(idxs) = snap.inbound_contract_adj.get(dst) {
            for &i in idxs {
                let c = &snap.contract_edges[i];
                if c.source_iri != *dst
                    && let Some(ent) = snap.entities.get(&c.source_iri)
                {
                    inbound_callers_set.insert(AffectedCallerSummary {
                        entity_iri: ent.iri.clone(),
                        entity_kind: ent.entity_kind.clone(),
                        repo_path: ent.repo_path.clone(),
                        qualified_name: ent.qualified_name.clone(),
                        signature: ent.signature.clone(),
                        relation_kind: "communicatesVia".to_string(),
                        target_iri: dst.clone(),
                    });
                }
            }
        }
    }
    let inbound_callers: Vec<AffectedCallerSummary> = inbound_callers_set.into_iter().collect();

    let mut domain_concepts = Vec::new();
    for c_iri in referenced_concepts {
        let Some(rec) = snap.concepts.get(&c_iri) else {
            continue;
        };
        let bound_entities: Vec<String> = snap
            .entities_by_concept
            .get(&c_iri)
            .map(|s| s.iter().cloned().collect())
            .unwrap_or_default();
        neighborhood_iris.insert(c_iri.clone());
        badges_by_iri.insert(
            c_iri.clone(),
            ordered_badges(snap.concept_badges.get(&c_iri)),
        );
        domain_concepts.push(DomainConceptDetail {
            concept_iri: c_iri,
            pref_label: rec.pref_label.clone(),
            alt_labels: rec.alt_labels.clone(),
            definition: rec.definition.clone(),
            broader_iris: rec.broader_iris.clone(),
            curation_state: rec.curation_state.clone(),
            bound_entity_count: bound_entities.len(),
            bound_entities,
        });
    }

    let matches_neighborhood = |candidate: &str| -> bool {
        if neighborhood_iris.contains(candidate) {
            return true;
        }
        if !candidate.contains('#') && candidate.starts_with("urn:grafr:entity:") {
            let slash = format!("{candidate}/");
            let hash = format!("{candidate}#");
            return neighborhood_iris
                .iter()
                .any(|iri| iri.starts_with(&slash) || iri.starts_with(&hash));
        }
        false
    };

    let active_change_operations: Vec<EvaluatedPlanOperation> = snap
        .plan_status
        .operations
        .iter()
        .filter(|op| {
            if op
                .bound_concept
                .as_deref()
                .is_some_and(|c| neighborhood_iris.contains(c))
            {
                return true;
            }
            if op
                .repo_path
                .as_deref()
                .is_some_and(|rp| matches_neighborhood(module_iri(rp).as_str()))
            {
                return true;
            }
            for ep in [
                Some(op.operation_iri.as_str()),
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
                if matches_neighborhood(ep) {
                    return true;
                }
            }
            op.violating_relations.iter().any(|vr| {
                matches_neighborhood(&vr.source_iri) || matches_neighborhood(&vr.target_iri)
            })
        })
        .cloned()
        .collect();

    let shacl_violations: Vec<ShaclViolation> = snap
        .shacl_violations
        .iter()
        .filter(|v| {
            matches_neighborhood(&v.focus_node)
                || v.value.as_deref().is_some_and(matches_neighborhood)
        })
        .cloned()
        .collect();

    let friendly_violations = translate_shacl_violations(snap, &shacl_violations);
    let linked_test_count = snap.linked_test_count_for_target(&target_iri_for_tests);

    Ok(EnrichedNeighborhoodResponse {
        iri: trimmed_target.to_string(),
        resolved_target_kind,
        hops,
        include_heuristic,
        seed_entities,
        entities,
        external_symbols,
        relations,
        contract_links,
        inbound_callers,
        domain_concepts,
        active_change_operations,
        shacl_violations,
        friendly_violations,
        linked_test_count,
        badges_by_iri,
    })
}

const MAX_PATH_FINDER_RESULTS: usize = 5;
const MAX_PATH_BFS_EXPANSIONS: usize = 12_000;

#[derive(Debug, Deserialize)]
pub struct GraphPathsQueryParams {
    pub from: String,
    pub to: String,
    #[serde(default)]
    pub max_depth: Option<usize>,
    #[serde(default)]
    pub include_heuristic: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathStep {
    pub source_iri: String,
    pub source_label: String,
    pub target_iri: String,
    pub target_label: String,
    pub predicate: String,
    pub confidence: String,
    pub plain_explanation: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphPath {
    pub steps: Vec<PathStep>,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathFinderResponse {
    pub from_iri: String,
    pub to_iri: String,
    pub max_depth: usize,
    pub found: bool,
    pub paths: Vec<GraphPath>,
    pub highlight_iris: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutiveOverviewResponse {
    pub executive_summary: ExecutiveSummary,
    pub capabilities: Vec<PortalConcept>,
    pub data_access_matrix: Vec<PortalDataAccessEntry>,
    pub vendor_footprint: Vec<PortalVendorEntry>,
    pub guardrails: Vec<PortalGuardrail>,
}

pub async fn get_graph_overview(State(state): State<ServerState>) -> Response {
    let handle = state.handle.clone();
    let res = tokio::task::spawn_blocking(move || {
        let root = handle.worktree_root().to_path_buf();
        handle.with_store_read(true, |store| {
            let snap = build_static_portal_snapshot(store, &root, true, false)?;
            Ok(ExecutiveOverviewResponse {
                executive_summary: snap.executive_summary,
                capabilities: snap.concepts,
                data_access_matrix: snap.data_access_matrix,
                vendor_footprint: snap.vendor_footprint,
                guardrails: snap.guardrails,
            })
        })
    })
    .await;

    match res {
        Ok(Ok(payload)) => (StatusCode::OK, Json(payload)).into_response(),
        Ok(Err(msg)) => bad_request(&msg),
        Err(join_err) => internal_error(&join_err.to_string()),
    }
}

pub async fn get_graph_paths(
    State(state): State<ServerState>,
    Query(params): Query<GraphPathsQueryParams>,
) -> Response {
    let from = params.from.trim().to_string();
    let to = params.to.trim().to_string();
    if from.is_empty() || to.is_empty() {
        return bad_request("both `from` and `to` query parameters must be non-empty");
    }
    let max_depth = params.max_depth.unwrap_or(6).clamp(1, 10);
    let include_heuristic = params.include_heuristic;
    let handle = state.handle.clone();
    let cache = Arc::clone(&state.snapshot_cache);

    let res = tokio::task::spawn_blocking(move || {
        let snap = cache
            .get_or_load(&handle, include_heuristic)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let directional_pairs = handle
            .with_store_read(true, |store| {
                let directional_preds: [(&str, String); 6] = [
                    ("readsFrom", format!("{GR_NAMESPACE}readsFrom")),
                    ("writesTo", format!("{GR_NAMESPACE}writesTo")),
                    ("callsEndpoint", format!("{GR_NAMESPACE}callsEndpoint")),
                    ("publishesTo", format!("{GR_NAMESPACE}publishesTo")),
                    ("subscribesTo", format!("{GR_NAMESPACE}subscribesTo")),
                    ("communicatesVia", format!("{GR_NAMESPACE}communicatesVia")),
                ];
                let mut pairs: BTreeMap<(String, String), BTreeSet<&'static str>> = BTreeMap::new();
                store
                    .for_each_graph_quad(GraphKind::Actual, |q| {
                        let pred = q.predicate.as_str();
                        if let Some((local, _)) =
                            directional_preds.iter().find(|(_, iri)| iri == pred)
                            && let (NamedOrBlankNode::NamedNode(s), Term::NamedNode(o)) =
                                (&q.subject, &q.object)
                        {
                            pairs
                                .entry((s.as_str().to_string(), o.as_str().to_string()))
                                .or_default()
                                .insert(*local);
                        }
                        Ok(())
                    })
                    .map_err(|e| e.to_string())?;
                Ok(pairs)
            })
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;

        compute_graph_paths(
            &snap,
            &directional_pairs,
            &from,
            &to,
            max_depth,
            include_heuristic,
        )
        .map_err(|msg| (StatusCode::NOT_FOUND, msg))
    })
    .await;

    match res {
        Ok(Ok(payload)) => (StatusCode::OK, Json(payload)).into_response(),
        Ok(Err((code, msg))) => (code, Json(serde_json::json!({ "error": msg }))).into_response(),
        Err(join_err) => internal_error(&join_err.to_string()),
    }
}

#[derive(Debug, Clone)]
struct PathAdjEdge {
    target: String,
    predicate: String,
    confidence: String,
    contract_keys: Vec<String>,
    reverse_rank: u8,
}

fn resolve_path_endpoint(
    snap: &WorkspaceGraphSnapshot,
    raw: &str,
) -> Result<ResolvedTarget, String> {
    if snap.external_packages.contains_key(raw) {
        let mut seeds = BTreeSet::from([raw.to_string()]);
        for (sym_iri, ext) in &snap.external_symbols {
            if ext.package_iri == raw {
                seeds.insert(sym_iri.clone());
            }
        }
        let (eco, pkg, _) = &snap.external_packages[raw];
        return Ok(ResolvedTarget {
            focal_iri: raw.to_string(),
            focal_label: format!("{eco}:{pkg}"),
            focal_kind: "external_package".to_string(),
            seed_entities: seeds,
            allow_modules: true,
        });
    }

    let mut target = resolve_graph_target(snap, raw)?;
    if target.focal_kind == "domain_concept"
        && let Some(subtree) = snap.concept_descendants.get(&target.focal_iri)
    {
        for sub_c in subtree {
            if let Some(bound) = snap.entities_by_concept.get(sub_c) {
                for ent_iri in bound {
                    if let Some(ent) = snap.entities.get(ent_iri) {
                        if ent.entity_kind == "Module" {
                            target.seed_entities.insert(ent_iri.clone());
                            if let Some(kids) = snap.module_children.get(ent_iri) {
                                for kid in kids {
                                    if snap
                                        .entities
                                        .get(kid)
                                        .is_some_and(|e| e.entity_kind != "Module")
                                    {
                                        target.seed_entities.insert(kid.clone());
                                    }
                                }
                            }
                        } else {
                            target.seed_entities.insert(ent_iri.clone());
                        }
                    }
                }
            }
        }
    } else if target.focal_kind == "module" {
        target.seed_entities.insert(target.focal_iri.clone());
        target.allow_modules = true;
    }

    Ok(target)
}

fn path_node_display_label(snap: &WorkspaceGraphSnapshot, iri: &str) -> String {
    if let Some(concept) = snap.concepts.get(iri) {
        return concept.pref_label.clone();
    }
    if let Some(ent) = snap.entities.get(iri) {
        let kind_slug = match ent.entity_kind.as_str() {
            "Endpoint" => "endpoint",
            "TypeDefinition" => "type_definition",
            "DataStore" => "data_store",
            "Callable" => "callable",
            "Module" => "module",
            _ => "code_entity",
        };
        let label = if ent.entity_kind == "Module" {
            ent.repo_path.as_str()
        } else {
            ent.qualified_name.as_str()
        };
        return humanize_display_name(
            kind_slug,
            Some(&ent.entity_kind),
            label,
            Some(&ent.repo_path),
        );
    }
    if let Some(ext) = snap.external_symbols.get(iri) {
        return match &ext.qualified_name {
            Some(sym) => format!("{}:{}#{sym}", ext.ecosystem, ext.package_name),
            None => format!("{}:{}", ext.ecosystem, ext.package_name),
        };
    }
    if let Some((eco, pkg, _)) = snap.external_packages.get(iri) {
        return format!("{eco}:{pkg}");
    }
    humanize_iri(iri)
}

fn format_path_step_explanation(
    src_label: &str,
    dst_label: &str,
    predicate: &str,
    contract_keys: &[String],
) -> String {
    match predicate {
        "calls" => format!("{src_label} calls {dst_label}"),
        "callsEndpoint" => format!("{src_label} calls API endpoint {dst_label}"),
        "readsFrom" => format!("{src_label} reads from {dst_label}"),
        "writesTo" => format!("{src_label} writes to {dst_label}"),
        "publishesTo" => format!("{src_label} publishes events to {dst_label}"),
        "subscribesTo" => format!("{src_label} subscribes to {dst_label}"),
        "communicatesVia" => {
            if !contract_keys.is_empty() {
                format!(
                    "{src_label} connects to {dst_label} via {}",
                    contract_keys.join(", ")
                )
            } else {
                format!("{src_label} connects to {dst_label}")
            }
        }
        "implements" => format!("{src_label} implements {dst_label}"),
        "implemented_by" => format!("{src_label} is implemented by {dst_label}"),
        "extends" | "inherits" => format!("{src_label} extends {dst_label}"),
        "extended_by" => format!("{src_label} is extended by {dst_label}"),
        "imports" => format!("{src_label} imports {dst_label}"),
        "contains" => format!("{src_label} contains {dst_label}"),
        _ => format!("{src_label} uses {dst_label}"),
    }
}

fn compute_graph_paths(
    snap: &WorkspaceGraphSnapshot,
    directional_pairs: &BTreeMap<(String, String), BTreeSet<&'static str>>,
    from_raw: &str,
    to_raw: &str,
    max_depth: usize,
    include_heuristic: bool,
) -> Result<PathFinderResponse, String> {
    let from_target = resolve_path_endpoint(snap, from_raw)?;
    let to_target = resolve_path_endpoint(snap, to_raw)?;

    if from_target.focal_iri == to_target.focal_iri {
        return Ok(PathFinderResponse {
            from_iri: from_target.focal_iri.clone(),
            to_iri: to_target.focal_iri,
            max_depth,
            found: true,
            paths: Vec::new(),
            highlight_iris: vec![from_target.focal_iri],
        });
    }

    let seed_set_includes_test = from_target
        .seed_entities
        .iter()
        .chain(to_target.seed_entities.iter())
        .any(|iri| {
            snap.entities
                .get(iri)
                .is_some_and(|e| is_excluded_test_entity(snap, iri, e))
        });

    let mut adj: HashMap<String, Vec<PathAdjEdge>> = HashMap::new();

    for rel in &snap.structural_edges {
        if rel.confidence == "heuristic" && !include_heuristic {
            continue;
        }
        if rel.kind.eq_ignore_ascii_case("verifies") && !seed_set_includes_test {
            continue;
        }
        if !seed_set_includes_test
            && (snap
                .entities
                .get(&rel.source_iri)
                .is_some_and(|e| is_excluded_test_entity(snap, &rel.source_iri, e))
                || snap
                    .entities
                    .get(&rel.target_iri)
                    .is_some_and(|e| is_excluded_test_entity(snap, &rel.target_iri, e)))
        {
            continue;
        }
        adj.entry(rel.source_iri.clone())
            .or_default()
            .push(PathAdjEdge {
                target: rel.target_iri.clone(),
                predicate: rel.kind.clone(),
                confidence: rel.confidence.clone(),
                contract_keys: Vec::new(),
                reverse_rank: 0,
            });
        if matches!(rel.kind.as_str(), "implements" | "extends" | "inherits") {
            let rev_pred = if rel.kind == "implements" {
                "implemented_by"
            } else {
                "extended_by"
            };
            adj.entry(rel.target_iri.clone())
                .or_default()
                .push(PathAdjEdge {
                    target: rel.source_iri.clone(),
                    predicate: rev_pred.to_string(),
                    confidence: rel.confidence.clone(),
                    contract_keys: Vec::new(),
                    reverse_rank: 1,
                });
        }
    }

    let mut keys_by_pair: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    for ce in &snap.contract_edges {
        keys_by_pair.insert(
            (ce.source_iri.clone(), ce.target_iri.clone()),
            ce.contract_keys.clone(),
        );
    }

    for ((src, dst), preds) in directional_pairs {
        let specific: Vec<&'static str> = preds
            .iter()
            .copied()
            .filter(|p| *p != "communicatesVia")
            .collect();
        let chosen_preds: Vec<&'static str> = if specific.is_empty() {
            preds.iter().copied().collect()
        } else {
            specific
        };
        let keys = keys_by_pair
            .get(&(src.clone(), dst.clone()))
            .cloned()
            .unwrap_or_default();
        for pred in chosen_preds {
            adj.entry(src.clone()).or_default().push(PathAdjEdge {
                target: dst.clone(),
                predicate: pred.to_string(),
                confidence: "resolved".to_string(),
                contract_keys: keys.clone(),
                reverse_rank: 0,
            });
        }
    }

    for ce in &snap.contract_edges {
        if directional_pairs.contains_key(&(ce.source_iri.clone(), ce.target_iri.clone())) {
            continue;
        }
        adj.entry(ce.source_iri.clone())
            .or_default()
            .push(PathAdjEdge {
                target: ce.target_iri.clone(),
                predicate: "communicatesVia".to_string(),
                confidence: "resolved".to_string(),
                contract_keys: ce.contract_keys.clone(),
                reverse_rank: 0,
            });
    }

    // Bridge external symbol -> external package and module -> module children when needed.
    for (sym_iri, ext) in &snap.external_symbols {
        if sym_iri != &ext.package_iri {
            adj.entry(sym_iri.clone()).or_default().push(PathAdjEdge {
                target: ext.package_iri.clone(),
                predicate: "dependsOn".to_string(),
                confidence: "resolved".to_string(),
                contract_keys: Vec::new(),
                reverse_rank: 0,
            });
        }
    }

    for list in adj.values_mut() {
        list.sort_by(|a, b| {
            a.reverse_rank
                .cmp(&b.reverse_rank)
                .then_with(|| a.predicate.cmp(&b.predicate))
                .then_with(|| a.target.cmp(&b.target))
        });
        list.dedup_by(|a, b| a.target == b.target && a.predicate == b.predicate);
    }

    let mut raw_paths: Vec<Vec<(String, PathAdjEdge)>> = Vec::new();
    let mut best_depth: Option<usize> = None;

    // Handle overlapping seed/target sets (e.g. from=Concept A, to=Entity inside Concept A).
    for seed in &from_target.seed_entities {
        if to_target.seed_entities.contains(seed) {
            let label = path_node_display_label(snap, seed);
            let step = PathStep {
                source_iri: from_target.focal_iri.clone(),
                source_label: from_target.focal_label.clone(),
                target_iri: seed.clone(),
                target_label: label.clone(),
                predicate: "contains".to_string(),
                confidence: "resolved".to_string(),
                plain_explanation: format!("{} contains {label}", from_target.focal_label),
            };
            let mut hi = BTreeSet::from([
                from_target.focal_iri.clone(),
                to_target.focal_iri.clone(),
                seed.clone(),
            ]);
            if let Some(m) = snap
                .entities
                .get(seed)
                .and_then(|e| e.enclosing_module.as_ref())
            {
                hi.insert(m.clone());
            }
            let summary = step.plain_explanation.clone();
            return Ok(PathFinderResponse {
                from_iri: from_target.focal_iri,
                to_iri: to_target.focal_iri,
                max_depth,
                found: true,
                paths: vec![GraphPath {
                    steps: vec![step],
                    summary,
                }],
                highlight_iris: hi.into_iter().collect(),
            });
        }
    }

    #[derive(Clone)]
    struct BfsItem {
        curr: String,
        trail: Vec<(String, PathAdjEdge)>,
        visited: BTreeSet<String>,
    }

    let mut queue: VecDeque<BfsItem> = VecDeque::new();
    let mut visit_counts: HashMap<String, usize> = HashMap::new();
    for seed in &from_target.seed_entities {
        let mut visited = BTreeSet::new();
        visited.insert(seed.clone());
        *visit_counts.entry(seed.clone()).or_default() += 1;
        queue.push_back(BfsItem {
            curr: seed.clone(),
            trail: Vec::new(),
            visited,
        });
    }

    let mut expansions = 0usize;
    while let Some(item) = queue.pop_front() {
        expansions += 1;
        if expansions > MAX_PATH_BFS_EXPANSIONS || raw_paths.len() >= MAX_PATH_FINDER_RESULTS {
            break;
        }
        let depth = item.trail.len();
        if let Some(bd) = best_depth
            && depth > bd + 1
        {
            break;
        }
        if depth >= max_depth {
            continue;
        }
        let Some(neighbors) = adj.get(&item.curr) else {
            continue;
        };
        for edge in neighbors {
            if item.visited.contains(&edge.target) {
                continue;
            }
            let next_depth = depth + 1;
            let mut next_trail = item.trail.clone();
            next_trail.push((item.curr.clone(), edge.clone()));

            if to_target.seed_entities.contains(&edge.target) {
                best_depth = Some(best_depth.map_or(next_depth, |b| b.min(next_depth)));
                raw_paths.push(next_trail);
                if raw_paths.len() >= MAX_PATH_FINDER_RESULTS {
                    break;
                }
                continue;
            }

            if let Some(bd) = best_depth
                && next_depth > bd
            {
                continue;
            }

            let vc = visit_counts.entry(edge.target.clone()).or_default();
            if *vc >= 4 {
                continue;
            }
            *vc += 1;

            let mut next_visited = item.visited.clone();
            next_visited.insert(edge.target.clone());
            queue.push_back(BfsItem {
                curr: edge.target.clone(),
                trail: next_trail,
                visited: next_visited,
            });
        }
    }

    let mut highlight_iris: BTreeSet<String> = BTreeSet::new();
    let mut paths: Vec<GraphPath> = Vec::with_capacity(raw_paths.len());
    let mut seen_summaries: BTreeSet<String> = BTreeSet::new();

    for trail in raw_paths {
        let mut steps = Vec::with_capacity(trail.len());
        let mut explanations = Vec::with_capacity(trail.len());
        for (src_iri, edge) in trail {
            let src_label = path_node_display_label(snap, &src_iri);
            let dst_label = path_node_display_label(snap, &edge.target);
            let plain_explanation = format_path_step_explanation(
                &src_label,
                &dst_label,
                &edge.predicate,
                &edge.contract_keys,
            );
            highlight_iris.insert(src_iri.clone());
            highlight_iris.insert(edge.target.clone());
            if let Some(m) = snap
                .entities
                .get(&src_iri)
                .and_then(|e| e.enclosing_module.as_ref())
            {
                highlight_iris.insert(m.clone());
            }
            if let Some(m) = snap
                .entities
                .get(&edge.target)
                .and_then(|e| e.enclosing_module.as_ref())
            {
                highlight_iris.insert(m.clone());
            }
            explanations.push(plain_explanation.clone());
            steps.push(PathStep {
                source_iri: src_iri,
                source_label: src_label,
                target_iri: edge.target,
                target_label: dst_label,
                predicate: edge.predicate,
                confidence: edge.confidence,
                plain_explanation,
            });
        }
        let summary = explanations.join(" → ");
        if seen_summaries.insert(summary.clone()) {
            paths.push(GraphPath { steps, summary });
        }
    }

    if !paths.is_empty() {
        highlight_iris.insert(from_target.focal_iri.clone());
        highlight_iris.insert(to_target.focal_iri.clone());
    }

    Ok(PathFinderResponse {
        from_iri: from_target.focal_iri,
        to_iri: to_target.focal_iri,
        max_depth,
        found: !paths.is_empty(),
        paths,
        highlight_iris: highlight_iris.into_iter().collect(),
    })
}
