//! Static Manager Portal snapshot builder, `--redact-source` enforcement, and offline HTML packager
//! (`grafr export html` and `GET /api/v1/export/snapshot`).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::{
    Json,
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use grafr_core::iri::{GR_NAMESPACE, GraphKind, normalize_repo_path};
use grafr_core::rdf::parse_canonical_turtle;
use grafr_core::store::GrafrStore;
use grafr_kernel::path_guard::{is_components_within_root, normalize_lexical_components};
use grafr_kernel::redaction::{
    RedactionCandidate, contains_sensitive_path_or_secret, is_redacted_snapshot_clean,
};
use grafr_mcp::context::{ArchitecturalInvariantSummary, collect_all_shape_files};
use grafr_verify::plan::summarize_edge_confidence;
use grafr_verify::report::{EdgeConfidenceSummary, ShaclViolation};
use grafr_verify::shacl_gate::{
    filter_and_normalize_actual_relations, run_shacl_validation_triples,
};
use oxrdf::{NamedOrBlankNode, Term, Triple};
use serde::{Deserialize, Serialize};

use crate::ServerState;
use crate::brief::{
    PlanBriefResponse, build_plan_brief_with_snapshot, build_reconciliation_report_from_snapshot,
};
use crate::explore::{EntitySourceResponse, load_worktree_invariants, translate_shacl_violations};
use crate::graph::{
    WorkspaceGraphSnapshot, bad_request, humanize_display_name, internal_error,
    is_excluded_test_entity, ordered_badges, resolve_concept_summary, resolve_entity_summary,
};
use crate::spa::iter_embedded_spa_assets;

pub const PORTAL_SNAPSHOT_SCHEMA_VERSION: &str = "1";
const MAX_PORTAL_SNIPPET_LINES: usize = 150;
const MAX_PORTAL_SNIPPETS: usize = 1000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CurationCoverageSummary {
    pub curated: usize,
    pub inferred: usize,
    pub unmapped: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestTraceabilitySummary {
    pub endpoints_with_tests: usize,
    pub total_endpoints: usize,
    pub coverage_percentage: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutiveSummary {
    pub repo_name: String,
    pub commit_sha: String,
    pub generated_at: String,
    pub language_breakdown: BTreeMap<String, usize>,
    pub total_capabilities: usize,
    pub total_modules: usize,
    pub total_entities: usize,
    pub total_endpoints: usize,
    pub total_datastores: usize,
    pub curation_coverage: CurationCoverageSummary,
    pub guardrail_count: usize,
    pub shacl_violation_count: usize,
    pub test_traceability: TestTraceabilitySummary,
    pub edge_confidence: EdgeConfidenceSummary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortalConcept {
    pub iri: String,
    pub pref_label: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub alt_labels: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub definition: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub broader_iris: Vec<String>,
    pub curation_state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary_source: Option<String>,
    pub member_module_count: usize,
    pub member_entity_count: usize,
    pub linked_test_count: usize,
    #[serde(default)]
    pub badges: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortalModule {
    pub iri: String,
    pub repo_path: String,
    pub display_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary_source: Option<String>,
    pub language: String,
    pub member_entity_count: usize,
    #[serde(default)]
    pub roles: Vec<String>,
    #[serde(default)]
    pub domain_concepts: Vec<String>,
    #[serde(default)]
    pub contract_keys: Vec<String>,
    pub linked_test_count: usize,
    #[serde(default)]
    pub badges: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortalEntity {
    pub iri: String,
    pub entity_kind: String,
    pub qualified_name: String,
    pub display_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary_source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enclosing_module: Option<String>,
    pub repo_path: String,
    pub language: String,
    pub visibility: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_line: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_line: Option<u32>,
    #[serde(default)]
    pub roles: Vec<String>,
    #[serde(default)]
    pub domain_concepts: Vec<String>,
    #[serde(default)]
    pub contract_keys: Vec<String>,
    pub linked_test_count: usize,
    #[serde(default)]
    pub badges: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortalExternalSymbol {
    pub iri: String,
    pub package_iri: String,
    pub ecosystem: String,
    pub package_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub qualified_name: Option<String>,
    pub display_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortalStructuralRelation {
    pub source: String,
    pub target: String,
    pub kind: String,
    pub confidence: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortalContractLink {
    pub source: String,
    pub target: String,
    #[serde(default)]
    pub predicates: Vec<String>,
    #[serde(default)]
    pub contract_keys: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortalDataAccessAccessor {
    pub entity_iri: String,
    pub display_name: String,
    pub repo_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub module_iri: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capability_iri: Option<String>,
    pub capability_label: String,
    #[serde(default)]
    pub predicates: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortalDataAccessEntry {
    pub data_store_iri: String,
    pub data_store_name: String,
    pub repo_path: String,
    #[serde(default)]
    pub contract_keys: Vec<String>,
    #[serde(default)]
    pub readers: Vec<PortalDataAccessAccessor>,
    #[serde(default)]
    pub writers: Vec<PortalDataAccessAccessor>,
    #[serde(default)]
    pub reader_capabilities: Vec<String>,
    #[serde(default)]
    pub writer_capabilities: Vec<String>,
    pub multi_writer: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortalVendorEntry {
    pub package_key: String,
    pub ecosystem: String,
    pub package_name: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub modules: Vec<String>,
    pub symbol_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortalGuardrail {
    pub shape_iri: String,
    pub relative_file: String,
    pub title: String,
    pub description: String,
    #[serde(default)]
    pub target_classes: Vec<String>,
    pub violation_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StaticPortalSnapshot {
    pub schema_version: String,
    pub redacted: bool,
    pub repo_name: String,
    pub commit_sha: String,
    pub generated_at: String,
    pub executive_summary: ExecutiveSummary,
    pub concepts: Vec<PortalConcept>,
    pub modules: Vec<PortalModule>,
    pub entities: Vec<PortalEntity>,
    pub external_symbols: Vec<PortalExternalSymbol>,
    pub relations: Vec<PortalStructuralRelation>,
    pub contracts: Vec<PortalContractLink>,
    pub data_access_matrix: Vec<PortalDataAccessEntry>,
    pub vendor_footprint: Vec<PortalVendorEntry>,
    pub guardrails: Vec<PortalGuardrail>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_plan_brief: Option<PlanBriefResponse>,
    #[serde(default)]
    pub source_snippets: BTreeMap<String, EntitySourceResponse>,
}

#[derive(Debug, Default, Deserialize)]
pub struct ExportSnapshotQueryParams {
    #[serde(default)]
    pub redact_source: bool,
    #[serde(default)]
    pub include_heuristic: bool,
}

pub async fn get_export_snapshot(
    State(state): State<ServerState>,
    Query(params): Query<ExportSnapshotQueryParams>,
) -> Response {
    let handle = state.handle.clone();
    let res = tokio::task::spawn_blocking(move || {
        let root = handle.worktree_root().to_path_buf();
        handle.with_store_read(true, |store| {
            build_static_portal_snapshot(
                store,
                &root,
                params.redact_source,
                params.include_heuristic,
            )
        })
    })
    .await;

    match res {
        Ok(Ok(snapshot)) => (StatusCode::OK, Json(snapshot)).into_response(),
        Ok(Err(msg)) => bad_request(&msg),
        Err(join_err) => internal_error(&join_err.to_string()),
    }
}

pub(crate) struct LoadedStoreContext {
    pub snap: WorkspaceGraphSnapshot,
    pub actual_triples: Vec<Triple>,
    pub invariants: Vec<ArchitecturalInvariantSummary>,
}

pub(crate) fn load_snapshot_and_triples_from_store(
    store: &GrafrStore,
    worktree_root: &Path,
    include_heuristic: bool,
) -> Result<LoadedStoreContext, String> {
    let collect = |kind: GraphKind| -> Result<Vec<Triple>, String> {
        let mut out = Vec::new();
        store
            .for_each_graph_quad(kind, |q| {
                out.push(Triple::new(q.subject, q.predicate, q.object));
                Ok(())
            })
            .map_err(|e| e.to_string())?;
        Ok(out)
    };

    let ontology_triples = collect(GraphKind::Ontology)?;
    let vocab_triples = collect(GraphKind::Vocabulary)?;
    let semantic_triples = collect(GraphKind::Semantic)?;
    let actual_triples = collect(GraphKind::Actual)?;
    let desired_triples = collect(GraphKind::Desired)?;

    let invariants = load_worktree_invariants(worktree_root)?;
    let shacl_violations = compute_shacl_violations_from_triples(
        worktree_root,
        &ontology_triples,
        &vocab_triples,
        &semantic_triples,
        &actual_triples,
    )?;

    let empty_failed = BTreeSet::new();
    let snap = WorkspaceGraphSnapshot::from_triples(
        worktree_root,
        &vocab_triples,
        &semantic_triples,
        &actual_triples,
        &desired_triples,
        include_heuristic,
        shacl_violations,
        &empty_failed,
        false,
    );

    Ok(LoadedStoreContext {
        snap,
        actual_triples,
        invariants,
    })
}

fn compute_shacl_violations_from_triples(
    worktree_root: &Path,
    ontology_triples: &[Triple],
    vocab_triples: &[Triple],
    semantic_triples: &[Triple],
    actual_triples: &[Triple],
) -> Result<Vec<ShaclViolation>, String> {
    let shapes_dir = worktree_root.join(".grafr/shapes");
    if !shapes_dir.is_dir() {
        return Ok(Vec::new());
    }
    let shape_paths = collect_all_shape_files(&shapes_dir).map_err(|e| e.to_string())?;
    if shape_paths.is_empty() {
        return Ok(Vec::new());
    }
    let mut all_shape_triples = Vec::new();
    for path in &shape_paths {
        let rel = path
            .strip_prefix(worktree_root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/");
        let raw = fs::read_to_string(path).map_err(|e| e.to_string())?;
        let triples = parse_canonical_turtle(&raw, &rel).map_err(|e| e.to_string())?;
        all_shape_triples.extend(triples);
    }
    if all_shape_triples.is_empty() {
        return Ok(Vec::new());
    }

    let (normalized_actual, _) = filter_and_normalize_actual_relations(actual_triples, false);
    let mut merged = Vec::with_capacity(
        ontology_triples.len()
            + vocab_triples.len()
            + semantic_triples.len()
            + normalized_actual.len(),
    );
    merged.extend(ontology_triples.iter().cloned());
    merged.extend(vocab_triples.iter().cloned());
    merged.extend(semantic_triples.iter().cloned());
    merged.extend(normalized_actual);
    run_shacl_validation_triples(merged, all_shape_triples).map_err(|e| e.to_string())
}

/// Builds a deterministic, versioned `StaticPortalSnapshot` directly from `store` and
/// `worktree_root`, enforcing `grafr_kernel::redaction` whenever `redact_source` is `true`.
pub fn build_static_portal_snapshot(
    store: &GrafrStore,
    worktree_root: &Path,
    redact_source: bool,
    include_heuristic: bool,
) -> Result<StaticPortalSnapshot, String> {
    let ctx = load_snapshot_and_triples_from_store(store, worktree_root, include_heuristic)?;
    build_static_portal_snapshot_from_context(&ctx, worktree_root, redact_source, include_heuristic)
}

pub(crate) fn build_static_portal_snapshot_from_context(
    ctx: &LoadedStoreContext,
    worktree_root: &Path,
    redact_source: bool,
    _include_heuristic: bool,
) -> Result<StaticPortalSnapshot, String> {
    let snap = &ctx.snap;
    let repo_name = resolve_repo_name(worktree_root);
    let commit_sha = resolve_short_commit_sha(worktree_root);
    let generated_at = current_utc_iso8601();

    // 1. Concepts
    let mut concepts = Vec::with_capacity(snap.concepts.len());
    for (iri, c) in &snap.concepts {
        let (mod_count, ent_count) = snap
            .concept_member_counts
            .get(iri)
            .copied()
            .unwrap_or((0, 0));
        let (summary, summary_source) = resolve_concept_summary(snap, iri, mod_count, ent_count);
        concepts.push(PortalConcept {
            iri: iri.clone(),
            pref_label: c.pref_label.clone(),
            alt_labels: c.alt_labels.clone(),
            definition: c.definition.clone(),
            broader_iris: c.broader_iris.clone(),
            curation_state: c.curation_state.clone(),
            summary,
            summary_source,
            member_module_count: mod_count,
            member_entity_count: ent_count,
            linked_test_count: snap.linked_test_count_for_target(iri),
            badges: ordered_badges(snap.concept_badges.get(iri)),
        });
    }

    // 2. Modules & non-test CodeEntities
    let mut modules = Vec::new();
    let mut entities = Vec::new();
    let mut non_test_entity_iris = BTreeSet::new();
    let mut language_breakdown: BTreeMap<String, usize> = BTreeMap::new();
    let mut total_endpoints = 0usize;
    let mut endpoints_with_tests = 0usize;
    let mut total_datastores = 0usize;
    let mut curated_count = 0usize;
    let mut inferred_count = 0usize;
    let mut unmapped_count = 0usize;

    for (iri, ent) in &snap.entities {
        if is_excluded_test_entity(snap, iri, ent) {
            continue;
        }
        if ent.entity_kind == "Module" {
            let kids = snap.module_children.get(iri);
            let non_test_kids: Vec<&String> = kids
                .into_iter()
                .flatten()
                .filter(|k| {
                    snap.entities
                        .get(*k)
                        .is_some_and(|ke| !is_excluded_test_entity(snap, k, ke))
                })
                .collect();

            let mut roles = ent.roles.clone();
            let mut mod_concepts = BTreeSet::new();
            let mut contracts = ent.contract_keys.clone();
            if let Some(bl) = snap.bindings_by_entity.get(iri) {
                for b in bl {
                    mod_concepts.insert(b.concept_iri.clone());
                }
            }
            for k in &non_test_kids {
                if let Some(ke) = snap.entities.get(*k) {
                    roles.extend(ke.roles.iter().cloned());
                    contracts.extend(ke.contract_keys.iter().cloned());
                }
                if let Some(bl) = snap.bindings_by_entity.get(*k) {
                    for b in bl {
                        mod_concepts.insert(b.concept_iri.clone());
                    }
                }
            }
            let (summary, summary_source) = resolve_entity_summary(snap, ent);
            let display_name = humanize_display_name(
                "module",
                Some("Module"),
                &ent.repo_path,
                Some(&ent.repo_path),
            );
            if non_test_kids.is_empty() && !ent.language.is_empty() {
                *language_breakdown.entry(ent.language.clone()).or_default() += 1;
            }
            modules.push(PortalModule {
                iri: iri.clone(),
                repo_path: ent.repo_path.clone(),
                display_name,
                summary,
                summary_source,
                language: ent.language.clone(),
                member_entity_count: non_test_kids.len(),
                roles: roles.into_iter().collect(),
                domain_concepts: mod_concepts.into_iter().collect(),
                contract_keys: contracts.into_iter().collect(),
                linked_test_count: snap.linked_test_count_for_entity(iri),
                badges: ordered_badges(snap.module_badges.get(iri)),
            });
            continue;
        }

        non_test_entity_iris.insert(iri.clone());
        if !ent.language.is_empty() {
            *language_breakdown.entry(ent.language.clone()).or_default() += 1;
        }

        let linked_tests = snap.linked_test_count_for_entity(iri);
        if ent.entity_kind == "Endpoint" {
            total_endpoints += 1;
            if linked_tests > 0 {
                endpoints_with_tests += 1;
            }
        } else if ent.entity_kind == "DataStore" {
            total_datastores += 1;
        }

        let badges = ordered_badges(snap.entity_badges.get(iri));
        let mod_badges = ent
            .enclosing_module
            .as_ref()
            .and_then(|m| snap.module_badges.get(m));
        if badges.iter().any(|b| b == "curated")
            || mod_badges.is_some_and(|mb| mb.contains("curated"))
        {
            curated_count += 1;
        } else if badges.iter().any(|b| b == "inferred")
            || mod_badges.is_some_and(|mb| mb.contains("inferred"))
        {
            inferred_count += 1;
        } else {
            unmapped_count += 1;
        }

        let kind_slug = match ent.entity_kind.as_str() {
            "Endpoint" => "endpoint",
            "TypeDefinition" => "type_definition",
            "DataStore" => "data_store",
            "Callable" => "callable",
            _ => "code_entity",
        };
        let display_name = humanize_display_name(
            kind_slug,
            Some(&ent.entity_kind),
            &ent.qualified_name,
            Some(&ent.repo_path),
        );
        let (summary, summary_source) = resolve_entity_summary(snap, ent);
        let mut domain_concepts = BTreeSet::new();
        if let Some(bl) = snap.bindings_by_entity.get(iri) {
            for b in bl {
                domain_concepts.insert(b.concept_iri.clone());
            }
        }
        if let Some(ref m_iri) = ent.enclosing_module
            && let Some(bl) = snap.bindings_by_entity.get(m_iri)
        {
            for b in bl {
                domain_concepts.insert(b.concept_iri.clone());
            }
        }

        entities.push(PortalEntity {
            iri: iri.clone(),
            entity_kind: ent.entity_kind.clone(),
            qualified_name: ent.qualified_name.clone(),
            display_name,
            summary,
            summary_source,
            enclosing_module: ent.enclosing_module.clone(),
            repo_path: ent.repo_path.clone(),
            language: ent.language.clone(),
            visibility: ent.visibility.clone(),
            signature: if redact_source {
                None
            } else {
                (!ent.signature.is_empty()).then(|| ent.signature.clone())
            },
            start_line: ent.start_line,
            end_line: ent.end_line,
            roles: ent.roles.iter().cloned().collect(),
            domain_concepts: domain_concepts.into_iter().collect(),
            contract_keys: ent.contract_keys.iter().cloned().collect(),
            linked_test_count: linked_tests,
            badges,
        });
    }

    // 3. External symbols
    let external_symbols: Vec<PortalExternalSymbol> = snap
        .external_symbols
        .iter()
        .map(|(iri, ext)| {
            let display_name = match &ext.qualified_name {
                Some(sym) => format!("{}:{}#{sym}", ext.ecosystem, ext.package_name),
                None => format!("{}:{}", ext.ecosystem, ext.package_name),
            };
            PortalExternalSymbol {
                iri: iri.clone(),
                package_iri: ext.package_iri.clone(),
                ecosystem: ext.ecosystem.clone(),
                package_name: ext.package_name.clone(),
                qualified_name: ext.qualified_name.clone(),
                display_name,
            }
        })
        .collect();

    // 4. Structural relations (keep all non-excluded endpoints, sorted canonically)
    let is_visible_node = |iri: &str| -> bool {
        snap.entities
            .get(iri)
            .is_some_and(|e| !is_excluded_test_entity(snap, iri, e))
            || snap.external_symbols.contains_key(iri)
            || snap.external_packages.contains_key(iri)
    };

    let mut relations: Vec<PortalStructuralRelation> = snap
        .structural_edges
        .iter()
        .filter(|rel| {
            // Preserve `verifies` edges even when source is a test entity so traceability stays visible.
            rel.kind.eq_ignore_ascii_case("verifies")
                || (is_visible_node(&rel.source_iri) && is_visible_node(&rel.target_iri))
        })
        .map(|rel| PortalStructuralRelation {
            source: rel.source_iri.clone(),
            target: rel.target_iri.clone(),
            kind: rel.kind.clone(),
            confidence: rel.confidence.clone(),
        })
        .collect();
    relations.sort_by(|a, b| {
        a.source
            .cmp(&b.source)
            .then_with(|| a.target.cmp(&b.target))
            .then_with(|| a.kind.cmp(&b.kind))
            .then_with(|| a.confidence.cmp(&b.confidence))
    });
    relations.dedup();

    // 5. Directional Contract Links parsed directly from `actual_triples`
    let contracts = collect_directional_contracts(snap, &ctx.actual_triples);

    // 6. Data Access Matrix (`DataStore` -> readers & writers grouped by Capability)
    let data_access_matrix = build_data_access_matrix(snap, &contracts);

    // 7. Vendor Footprint (`ecosystem:package` -> Capabilities & Modules)
    let vendor_footprint = build_vendor_footprint(snap);

    // 8. Guardrails
    let guardrails = build_portal_guardrails(snap, &ctx.invariants);

    // 9. Active Change Plan brief
    let active_plan_brief = if snap.plan_status.active {
        let plan_report =
            build_reconciliation_report_from_snapshot(snap, ctx.invariants.clone(), false);
        Some(build_plan_brief_with_snapshot(&plan_report, Some(snap)))
    } else {
        None
    };

    // 10. Source snippets (strictly empty when `redact_source` is true)
    let mut source_snippets = BTreeMap::new();
    if !redact_source {
        for ent_iri in non_test_entity_iris.iter().take(MAX_PORTAL_SNIPPETS) {
            if let Ok(snippet) = load_bounded_entity_source(worktree_root, snap, ent_iri) {
                source_snippets.insert(ent_iri.clone(), snippet);
            }
        }
    }

    let edge_confidence = summarize_edge_confidence(&ctx.actual_triples, &BTreeSet::new());
    let test_coverage_pct = endpoints_with_tests
        .saturating_mul(100)
        .checked_div(total_endpoints)
        .map_or(100, |pct| pct.min(100) as u8);

    let executive_summary = ExecutiveSummary {
        repo_name: repo_name.clone(),
        commit_sha: commit_sha.clone(),
        generated_at: generated_at.clone(),
        language_breakdown,
        total_capabilities: concepts.len(),
        total_modules: modules.len(),
        total_entities: entities.len(),
        total_endpoints,
        total_datastores,
        curation_coverage: CurationCoverageSummary {
            curated: curated_count,
            inferred: inferred_count,
            unmapped: unmapped_count,
        },
        guardrail_count: guardrails.len(),
        shacl_violation_count: snap.shacl_violations.len(),
        test_traceability: TestTraceabilitySummary {
            endpoints_with_tests,
            total_endpoints,
            coverage_percentage: test_coverage_pct,
        },
        edge_confidence,
    };

    let mut snapshot = StaticPortalSnapshot {
        schema_version: PORTAL_SNAPSHOT_SCHEMA_VERSION.to_string(),
        redacted: redact_source,
        repo_name,
        commit_sha,
        generated_at,
        executive_summary,
        concepts,
        modules,
        entities,
        external_symbols,
        relations,
        contracts,
        data_access_matrix,
        vendor_footprint,
        guardrails,
        active_plan_brief,
        source_snippets,
    };

    if redact_source {
        sanitize_portal_snapshot(&mut snapshot, worktree_root);
        validate_redacted_portal_snapshot(&snapshot, worktree_root)?;
    }

    Ok(snapshot)
}

/// Deterministically redacts host paths, daemon runtime paths (`daemon.json`/`daemon.sock`/
/// `daemon.lock`), bearer/session tokens, private keys, and API key prefixes in free-text prose
/// so curated docstrings/descriptions remain safe for executive `--redact-source` exports while
/// still validating fail-closed through `grafr_kernel::redaction::is_redacted_snapshot_clean`.
pub fn sanitize_redacted_prose(text: &str, worktree_root: &Path) -> String {
    let mut working = text.to_string();
    for needle in collect_worktree_host_needles(worktree_root) {
        if working.contains(&needle) {
            working = working.replace(&needle, "[redacted-path]");
        }
    }

    let bytes = working.as_bytes();
    let mut out = String::with_capacity(working.len());
    let mut i = 0usize;

    while i < bytes.len() {
        if (starts_with_bytes(bytes, i, b"/Users/") || starts_with_bytes(bytes, i, b"/home/"))
            && is_path_boundary(bytes, i)
        {
            i = scan_path_token_end(bytes, i + 6);
            out.push_str("[redacted-path]");
            continue;
        }

        if i + 2 < bytes.len()
            && bytes[i].is_ascii_alphabetic()
            && bytes[i + 1] == b':'
            && bytes[i + 2] == b'\\'
            && is_token_boundary(bytes, i)
        {
            i = scan_path_token_end(bytes, i + 3);
            out.push_str("[redacted-path]");
            continue;
        }

        if starts_with_bytes(bytes, i, b"\\\\?\\") {
            i = scan_path_token_end(bytes, i + 4);
            out.push_str("[redacted-path]");
            continue;
        }

        if starts_with_ascii_ci_bytes(bytes, i, b"daemon.json")
            || starts_with_ascii_ci_bytes(bytes, i, b"daemon.sock")
            || starts_with_ascii_ci_bytes(bytes, i, b"daemon.lock")
        {
            i += 11;
            out.push_str("[redacted-daemon-path]");
            continue;
        }

        if starts_with_bytes(bytes, i, b"grafr_session=") {
            i = scan_path_token_end(bytes, i + 14);
            out.push_str("[redacted-session]");
            continue;
        }

        if starts_with_ascii_ci_bytes(bytes, i, b"bearer ")
            && is_token_boundary(bytes, i)
            && i + 7 < bytes.len()
            && !bytes[i + 7].is_ascii_whitespace()
        {
            let mut end = scan_path_token_end(bytes, i + 7);
            if end == i + 7 {
                end = advance_one_utf8_char(&working, i + 7);
            }
            i = end;
            out.push_str("[redacted-bearer]");
            continue;
        }

        if starts_with_bytes(bytes, i, b"-----BEGIN ") {
            let mut end = i + 11;
            if let Some(rel_end) = working[end..].find("-----") {
                end += rel_end + 5;
            } else {
                while end < bytes.len() && bytes[end] != b'\n' && bytes[end] != b'\r' {
                    end += 1;
                }
            }
            i = end;
            out.push_str("[redacted-key]");
            continue;
        }

        if starts_with_bytes(bytes, i, b"ghp_") {
            i = scan_secret_token_end(bytes, i + 4);
            out.push_str("[redacted-token]");
            continue;
        }

        if starts_with_bytes(bytes, i, b"xoxb-") {
            i = scan_secret_token_end(bytes, i + 5);
            out.push_str("[redacted-token]");
            continue;
        }

        if starts_with_bytes(bytes, i, b"sk-")
            && is_token_boundary(bytes, i)
            && i + 3 < bytes.len()
            && (bytes[i + 3].is_ascii_alphanumeric() || bytes[i + 3] == b'_')
        {
            i = scan_secret_token_end(bytes, i + 3);
            out.push_str("[redacted-token]");
            continue;
        }

        if bytes[i] < 0x80 {
            out.push(bytes[i] as char);
            i += 1;
        } else if let Some(ch) = working[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            i += 1;
        }
    }

    out
}

fn sanitize_portal_snapshot(snapshot: &mut StaticPortalSnapshot, worktree_root: &Path) {
    let clean_str = |s: &mut String| {
        if contains_sensitive_path_or_secret(s) || contains_worktree_host_path(s, worktree_root) {
            *s = sanitize_redacted_prose(s, worktree_root);
        }
    };
    let clean_opt = |opt: &mut Option<String>| {
        if let Some(s) = opt {
            *s = sanitize_redacted_prose(s, worktree_root);
        }
    };

    snapshot.repo_name = sanitize_redacted_prose(&snapshot.repo_name, worktree_root);
    snapshot.commit_sha = sanitize_redacted_prose(&snapshot.commit_sha, worktree_root);
    snapshot.executive_summary.repo_name =
        sanitize_redacted_prose(&snapshot.executive_summary.repo_name, worktree_root);
    snapshot.executive_summary.commit_sha =
        sanitize_redacted_prose(&snapshot.executive_summary.commit_sha, worktree_root);

    for c in &mut snapshot.concepts {
        clean_str(&mut c.iri);
        c.pref_label = sanitize_redacted_prose(&c.pref_label, worktree_root);
        for alt in &mut c.alt_labels {
            *alt = sanitize_redacted_prose(alt, worktree_root);
        }
        clean_opt(&mut c.definition);
        clean_opt(&mut c.summary);
        for b in &mut c.broader_iris {
            clean_str(b);
        }
    }

    for m in &mut snapshot.modules {
        clean_str(&mut m.iri);
        clean_str(&mut m.repo_path);
        m.display_name = sanitize_redacted_prose(&m.display_name, worktree_root);
        clean_opt(&mut m.summary);
        for k in &mut m.contract_keys {
            clean_str(k);
        }
        for dc in &mut m.domain_concepts {
            clean_str(dc);
        }
    }

    for e in &mut snapshot.entities {
        clean_str(&mut e.iri);
        clean_str(&mut e.qualified_name);
        e.display_name = sanitize_redacted_prose(&e.display_name, worktree_root);
        clean_opt(&mut e.summary);
        if let Some(ref mut em) = e.enclosing_module {
            clean_str(em);
        }
        clean_str(&mut e.repo_path);
        for k in &mut e.contract_keys {
            clean_str(k);
        }
        for dc in &mut e.domain_concepts {
            clean_str(dc);
        }
    }

    for ext in &mut snapshot.external_symbols {
        clean_str(&mut ext.iri);
        clean_str(&mut ext.package_iri);
        ext.package_name = sanitize_redacted_prose(&ext.package_name, worktree_root);
        clean_opt(&mut ext.qualified_name);
        ext.display_name = sanitize_redacted_prose(&ext.display_name, worktree_root);
    }

    for rel in &mut snapshot.relations {
        clean_str(&mut rel.source);
        clean_str(&mut rel.target);
    }

    for c in &mut snapshot.contracts {
        clean_str(&mut c.source);
        clean_str(&mut c.target);
        for k in &mut c.contract_keys {
            clean_str(k);
        }
    }

    for entry in &mut snapshot.data_access_matrix {
        clean_str(&mut entry.data_store_iri);
        entry.data_store_name = sanitize_redacted_prose(&entry.data_store_name, worktree_root);
        clean_str(&mut entry.repo_path);
        for k in &mut entry.contract_keys {
            clean_str(k);
        }
        for acc in entry.readers.iter_mut().chain(entry.writers.iter_mut()) {
            clean_str(&mut acc.entity_iri);
            acc.display_name = sanitize_redacted_prose(&acc.display_name, worktree_root);
            clean_str(&mut acc.repo_path);
            if let Some(ref mut m) = acc.module_iri {
                clean_str(m);
            }
            if let Some(ref mut cap) = acc.capability_iri {
                clean_str(cap);
            }
            acc.capability_label = sanitize_redacted_prose(&acc.capability_label, worktree_root);
        }
        for rc in &mut entry.reader_capabilities {
            *rc = sanitize_redacted_prose(rc, worktree_root);
        }
        for wc in &mut entry.writer_capabilities {
            *wc = sanitize_redacted_prose(wc, worktree_root);
        }
    }

    for v in &mut snapshot.vendor_footprint {
        v.package_key = sanitize_redacted_prose(&v.package_key, worktree_root);
        v.package_name = sanitize_redacted_prose(&v.package_name, worktree_root);
        for cap in &mut v.capabilities {
            *cap = sanitize_redacted_prose(cap, worktree_root);
        }
        for m in &mut v.modules {
            clean_str(m);
        }
    }

    for g in &mut snapshot.guardrails {
        clean_str(&mut g.shape_iri);
        clean_str(&mut g.relative_file);
        g.title = sanitize_redacted_prose(&g.title, worktree_root);
        g.description = sanitize_redacted_prose(&g.description, worktree_root);
        for tc in &mut g.target_classes {
            clean_str(tc);
        }
    }

    if let Some(ref mut brief) = snapshot.active_plan_brief {
        brief.scope_summary = sanitize_redacted_prose(&brief.scope_summary, worktree_root);
        for cap in &mut brief.affected_capabilities {
            *cap = sanitize_redacted_prose(cap, worktree_root);
        }
        for m in &mut brief.affected_modules {
            clean_str(m);
        }
        brief.agent_prompt = sanitize_redacted_prose(&brief.agent_prompt, worktree_root);
        brief.markdown_spec = sanitize_redacted_prose(&brief.markdown_spec, worktree_root);
    }
}

fn starts_with_bytes(haystack: &[u8], idx: usize, needle: &[u8]) -> bool {
    idx + needle.len() <= haystack.len() && &haystack[idx..idx + needle.len()] == needle
}

fn starts_with_ascii_ci_bytes(haystack: &[u8], idx: usize, needle_lower: &[u8]) -> bool {
    if idx + needle_lower.len() > haystack.len() {
        return false;
    }
    haystack[idx..idx + needle_lower.len()]
        .iter()
        .zip(needle_lower.iter())
        .all(|(a, b)| a.to_ascii_lowercase() == *b)
}

fn is_path_boundary(bytes: &[u8], idx: usize) -> bool {
    if idx == 0 {
        return true;
    }
    let prev = bytes[idx - 1];
    if !(prev.is_ascii_alphanumeric()
        || prev == b'_'
        || prev == b'-'
        || prev == b'.'
        || prev == b'/')
    {
        return true;
    }
    idx >= 7 && &bytes[idx - 7..idx] == b"file://"
}

fn is_token_boundary(bytes: &[u8], idx: usize) -> bool {
    if idx == 0 {
        return true;
    }
    let prev = bytes[idx - 1];
    !(prev.is_ascii_alphanumeric() || prev == b'_' || prev == b'-')
}

fn scan_path_token_end(bytes: &[u8], mut idx: usize) -> usize {
    while idx < bytes.len()
        && !bytes[idx].is_ascii_whitespace()
        && !matches!(
            bytes[idx],
            b'"' | b'\'' | b'`' | b')' | b']' | b'}' | b'<' | b'>' | b',' | b';'
        )
    {
        idx += 1;
    }
    idx
}

fn scan_secret_token_end(bytes: &[u8], mut idx: usize) -> usize {
    while idx < bytes.len()
        && (bytes[idx].is_ascii_alphanumeric() || matches!(bytes[idx], b'_' | b'-'))
    {
        idx += 1;
    }
    idx
}

fn advance_one_utf8_char(s: &str, idx: usize) -> usize {
    s.get(idx..)
        .and_then(|sub| sub.chars().next())
        .map_or(idx + 1, |ch| idx + ch.len_utf8())
}

fn collect_worktree_host_needles(worktree_root: &Path) -> Vec<String> {
    let mut needles = Vec::new();
    let raw = worktree_root.to_string_lossy().into_owned();
    if !raw.is_empty() && raw != "/" {
        needles.push(raw.replace('\\', "/"));
        needles.push(raw);
    }
    if let Ok(canon) = fs::canonicalize(worktree_root) {
        let cstr = canon.to_string_lossy().into_owned();
        if !cstr.is_empty() && cstr != "/" {
            needles.push(cstr.replace('\\', "/"));
            needles.push(cstr);
        }
    }
    needles.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    needles.dedup();
    needles
}

/// Validates a redacted `StaticPortalSnapshot` through `grafr_kernel::redaction` before writing
/// to disk, failing closed if any snippet, host path, daemon metadata, or secret leaks.
pub fn validate_redacted_portal_snapshot(
    snapshot: &StaticPortalSnapshot,
    worktree_root: &Path,
) -> Result<(), String> {
    if !snapshot.redacted {
        return Err("expected redacted=true on redacted StaticPortalSnapshot".to_string());
    }
    let has_signatures = snapshot.entities.iter().any(|e| e.signature.is_some());
    if has_signatures {
        return Err(
            "redacted StaticPortalSnapshot must strip all raw entity signatures".to_string(),
        );
    }

    let serialized = serde_json::to_string(snapshot).map_err(|e| e.to_string())?;
    let has_abs_host_paths = contains_worktree_host_path(&serialized, worktree_root);
    let samples = [serialized.as_str()];
    let candidate = RedactionCandidate {
        has_source_snippets: !snapshot.source_snippets.is_empty(),
        has_abs_host_paths,
        has_daemon_tokens: false,
        raw_text_samples: &samples,
    };

    if !is_redacted_snapshot_clean(&candidate) {
        return Err(
            "redacted portal snapshot rejected by grafr_kernel::redaction policy: sensitive path, snippet, or token detected"
                .to_string(),
        );
    }
    Ok(())
}

pub(crate) fn contains_worktree_host_path(haystack: &str, worktree_root: &Path) -> bool {
    collect_worktree_host_needles(worktree_root)
        .iter()
        .any(|n| haystack.contains(n.as_str()))
}

fn collect_directional_contracts(
    snap: &WorkspaceGraphSnapshot,
    actual_triples: &[Triple],
) -> Vec<PortalContractLink> {
    let directional_preds: [(&str, String); 6] = [
        ("readsFrom", format!("{GR_NAMESPACE}readsFrom")),
        ("writesTo", format!("{GR_NAMESPACE}writesTo")),
        ("callsEndpoint", format!("{GR_NAMESPACE}callsEndpoint")),
        ("publishesTo", format!("{GR_NAMESPACE}publishesTo")),
        ("subscribesTo", format!("{GR_NAMESPACE}subscribesTo")),
        ("communicatesVia", format!("{GR_NAMESPACE}communicatesVia")),
    ];

    let mut pair_preds: BTreeMap<(String, String), BTreeSet<String>> = BTreeMap::new();
    for t in actual_triples {
        let pred_iri = t.predicate.as_str();
        let Some((local, _)) = directional_preds.iter().find(|(_, iri)| iri == pred_iri) else {
            continue;
        };
        let (NamedOrBlankNode::NamedNode(s), Term::NamedNode(o)) = (&t.subject, &t.object) else {
            continue;
        };
        pair_preds
            .entry((s.as_str().to_string(), o.as_str().to_string()))
            .or_default()
            .insert((*local).to_string());
    }

    let mut keys_by_pair: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    for ce in &snap.contract_edges {
        keys_by_pair.insert(
            (ce.source_iri.clone(), ce.target_iri.clone()),
            ce.contract_keys.clone(),
        );
        pair_preds
            .entry((ce.source_iri.clone(), ce.target_iri.clone()))
            .or_default()
            .insert("communicatesVia".to_string());
    }

    pair_preds
        .into_iter()
        .map(|((source, target), preds)| {
            let contract_keys = keys_by_pair
                .get(&(source.clone(), target.clone()))
                .cloned()
                .unwrap_or_default();
            PortalContractLink {
                source,
                target,
                predicates: preds.into_iter().collect(),
                contract_keys,
            }
        })
        .collect()
}

fn primary_concept_label_for_entity(
    snap: &WorkspaceGraphSnapshot,
    ent_iri: &str,
    enclosing_module: Option<&str>,
) -> (Option<String>, String) {
    let pick = |iri: &str| -> Option<(Option<String>, String)> {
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
        Some((Some(chosen.concept_iri.clone()), label))
    };

    pick(ent_iri)
        .or_else(|| enclosing_module.and_then(pick))
        .unwrap_or((None, "Unmapped".to_string()))
}

fn build_data_access_matrix(
    snap: &WorkspaceGraphSnapshot,
    contracts: &[PortalContractLink],
) -> Vec<PortalDataAccessEntry> {
    let mut store_iris = BTreeSet::new();
    for (iri, ent) in &snap.entities {
        if ent.entity_kind == "DataStore" {
            store_iris.insert(iri.clone());
        }
    }
    for link in contracts {
        if link
            .predicates
            .iter()
            .any(|p| p == "readsFrom" || p == "writesTo")
        {
            store_iris.insert(link.target.clone());
        }
    }

    let mut entries = Vec::new();
    for ds_iri in store_iris {
        let ds_ent = snap.entities.get(&ds_iri);
        let ds_name = ds_ent
            .map(|e| {
                humanize_display_name(
                    "data_store",
                    Some(&e.entity_kind),
                    &e.qualified_name,
                    Some(&e.repo_path),
                )
            })
            .unwrap_or_else(|| ds_iri.clone());
        let ds_path = ds_ent.map(|e| e.repo_path.clone()).unwrap_or_default();
        let ds_keys = ds_ent
            .map(|e| e.contract_keys.iter().cloned().collect())
            .unwrap_or_default();

        let mut readers = Vec::new();
        let mut writers = Vec::new();

        for link in contracts {
            if link.target != ds_iri {
                continue;
            }
            let is_reader = link.predicates.iter().any(|p| p == "readsFrom");
            let is_writer = link.predicates.iter().any(|p| p == "writesTo");
            let is_fallback_comm =
                !is_reader && !is_writer && link.predicates.iter().any(|p| p == "communicatesVia");
            if !is_reader && !is_writer && !is_fallback_comm {
                continue;
            }

            let Some(src_ent) = snap.entities.get(&link.source) else {
                continue;
            };
            if is_excluded_test_entity(snap, &link.source, src_ent) {
                continue;
            }
            let (cap_iri, cap_label) = primary_concept_label_for_entity(
                snap,
                &link.source,
                src_ent.enclosing_module.as_deref(),
            );
            let accessor = PortalDataAccessAccessor {
                entity_iri: link.source.clone(),
                display_name: humanize_display_name(
                    "callable",
                    Some(&src_ent.entity_kind),
                    &src_ent.qualified_name,
                    Some(&src_ent.repo_path),
                ),
                repo_path: src_ent.repo_path.clone(),
                module_iri: src_ent.enclosing_module.clone(),
                capability_iri: cap_iri,
                capability_label: cap_label,
                predicates: link.predicates.clone(),
            };

            if is_reader || is_fallback_comm {
                readers.push(accessor.clone());
            }
            if is_writer {
                writers.push(accessor);
            }
        }

        let sort_accessors = |list: &mut Vec<PortalDataAccessAccessor>| {
            list.sort_by(|a, b| {
                a.capability_label
                    .cmp(&b.capability_label)
                    .then_with(|| a.repo_path.cmp(&b.repo_path))
                    .then_with(|| a.entity_iri.cmp(&b.entity_iri))
            });
            list.dedup_by(|a, b| a.entity_iri == b.entity_iri);
        };
        sort_accessors(&mut readers);
        sort_accessors(&mut writers);

        let reader_capabilities: Vec<String> = readers
            .iter()
            .map(|r| r.capability_label.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let writer_capabilities: Vec<String> = writers
            .iter()
            .map(|w| w.capability_label.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let distinct_writer_modules: BTreeSet<&str> =
            writers.iter().map(|w| w.repo_path.as_str()).collect();
        let multi_writer = writer_capabilities.len() > 1 || distinct_writer_modules.len() > 1;

        entries.push(PortalDataAccessEntry {
            data_store_iri: ds_iri,
            data_store_name: ds_name,
            repo_path: ds_path,
            contract_keys: ds_keys,
            readers,
            writers,
            reader_capabilities,
            writer_capabilities,
            multi_writer,
        });
    }

    entries.sort_by(|a, b| {
        a.data_store_name
            .cmp(&b.data_store_name)
            .then_with(|| a.data_store_iri.cmp(&b.data_store_iri))
    });
    entries
}

fn build_vendor_footprint(snap: &WorkspaceGraphSnapshot) -> Vec<PortalVendorEntry> {
    #[derive(Default)]
    struct Acc {
        ecosystem: String,
        package_name: String,
        capabilities: BTreeSet<String>,
        modules: BTreeSet<String>,
        symbols: BTreeSet<String>,
        fallback_symbol_count: usize,
    }

    let mut by_pkg: BTreeMap<String, Acc> = BTreeMap::new();
    for (sym_iri, ext) in &snap.external_symbols {
        let key = format!("{}:{}", ext.ecosystem, ext.package_name);
        let entry = by_pkg.entry(key).or_insert_with(|| Acc {
            ecosystem: ext.ecosystem.clone(),
            package_name: ext.package_name.clone(),
            ..Acc::default()
        });
        if ext.qualified_name.is_some() {
            entry.symbols.insert(sym_iri.clone());
        } else {
            entry.fallback_symbol_count = entry.fallback_symbol_count.max(1);
        }
    }

    for rel in &snap.structural_edges {
        let Some(ext) = snap.external_symbols.get(&rel.target_iri) else {
            continue;
        };
        let key = format!("{}:{}", ext.ecosystem, ext.package_name);
        let entry = by_pkg.entry(key).or_insert_with(|| Acc {
            ecosystem: ext.ecosystem.clone(),
            package_name: ext.package_name.clone(),
            ..Acc::default()
        });
        if let Some(src_ent) = snap.entities.get(&rel.source_iri) {
            if is_excluded_test_entity(snap, &rel.source_iri, src_ent) {
                continue;
            }
            if !src_ent.repo_path.is_empty() {
                entry.modules.insert(src_ent.repo_path.clone());
            }
            if let Some(bl) = snap.bindings_by_entity.get(&rel.source_iri) {
                for b in bl {
                    if let Some(c) = snap.concepts.get(&b.concept_iri) {
                        entry.capabilities.insert(c.pref_label.clone());
                    }
                }
            }
            if let Some(ref mod_iri) = src_ent.enclosing_module
                && let Some(bl) = snap.bindings_by_entity.get(mod_iri)
            {
                for b in bl {
                    if let Some(c) = snap.concepts.get(&b.concept_iri) {
                        entry.capabilities.insert(c.pref_label.clone());
                    }
                }
            }
        }
    }

    by_pkg
        .into_iter()
        .map(|(package_key, acc)| PortalVendorEntry {
            package_key,
            ecosystem: acc.ecosystem,
            package_name: acc.package_name,
            capabilities: acc.capabilities.into_iter().collect(),
            modules: acc.modules.into_iter().collect(),
            symbol_count: acc.symbols.len().max(acc.fallback_symbol_count),
        })
        .collect()
}

fn build_portal_guardrails(
    snap: &WorkspaceGraphSnapshot,
    invariants: &[ArchitecturalInvariantSummary],
) -> Vec<PortalGuardrail> {
    let friendly = translate_shacl_violations(snap, &snap.shacl_violations);
    let mut violation_counts: BTreeMap<String, usize> = BTreeMap::new();
    for v in &snap.shacl_violations {
        if let Some(ref shape) = v.source_shape {
            *violation_counts.entry(shape.clone()).or_default() += 1;
        }
    }

    let mut guardrails: Vec<PortalGuardrail> = invariants
        .iter()
        .map(|inv| {
            let short = inv
                .shape_iri
                .rsplit(['#', '/'])
                .next()
                .unwrap_or(&inv.shape_iri);
            let title = humanize_display_name("code_entity", None, short, None);
            let description = if inv.messages.is_empty() {
                format!(
                    "Architectural guardrail defined in `{}`.",
                    inv.relative_file
                )
            } else {
                inv.messages.join(" ")
            };
            let target_classes: Vec<String> = inv
                .target_classes
                .iter()
                .map(|c| c.strip_prefix(GR_NAMESPACE).unwrap_or(c).to_string())
                .collect();
            let vcount = violation_counts.get(&inv.shape_iri).copied().unwrap_or(0);
            PortalGuardrail {
                shape_iri: inv.shape_iri.clone(),
                relative_file: inv.relative_file.clone(),
                title,
                description,
                target_classes,
                violation_count: vcount,
            }
        })
        .collect();

    if guardrails.is_empty() && !friendly.is_empty() {
        for fv in friendly {
            guardrails.push(PortalGuardrail {
                shape_iri: fv.focus_node.clone(),
                relative_file: ".grafr/shapes/architecture.shacl.ttl".to_string(),
                title: fv.display_name,
                description: fv.plain_message,
                target_classes: Vec::new(),
                violation_count: 1,
            });
        }
    }

    guardrails.sort_by(|a, b| a.shape_iri.cmp(&b.shape_iri));
    guardrails
}

fn path_string_components(path: &Path) -> Vec<String> {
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
    out
}

fn load_bounded_entity_source(
    worktree_root: &Path,
    snap: &WorkspaceGraphSnapshot,
    iri: &str,
) -> Result<EntitySourceResponse, String> {
    let ent = snap
        .entities
        .get(iri)
        .ok_or_else(|| format!("entity '{iri}' not found"))?;
    let raw_rel = ent.repo_path.trim();
    if raw_rel.is_empty()
        || raw_rel.contains('\0')
        || raw_rel.starts_with('/')
        || raw_rel.starts_with('\\')
        || Path::new(raw_rel).is_absolute()
    {
        return Err("invalid entity repo_path".to_string());
    }
    let norm_rel = normalize_repo_path(raw_rel);
    let split_parts: Vec<&str> = norm_rel.split('/').collect();
    let norm_parts = normalize_lexical_components(false, &split_parts);
    if norm_parts.is_empty() || norm_parts.contains(&"..") {
        return Err("path escapes repository root".to_string());
    }

    let canonical_root = fs::canonicalize(worktree_root).map_err(|e| e.to_string())?;
    let mut joined = canonical_root.clone();
    for seg in &norm_parts {
        joined.push(seg);
    }
    let canonical_target = fs::canonicalize(&joined).map_err(|e| e.to_string())?;
    let root_comps = path_string_components(&canonical_root);
    let target_comps = path_string_components(&canonical_target);
    let root_refs: Vec<&str> = root_comps.iter().map(String::as_str).collect();
    let target_refs: Vec<&str> = target_comps.iter().map(String::as_str).collect();
    if !is_components_within_root(&target_refs, &root_refs) {
        return Err("symlink escapes repository root".to_string());
    }

    let content = fs::read_to_string(&canonical_target).map_err(|e| e.to_string())?;
    let lines: Vec<&str> = content.lines().collect();
    if lines.is_empty() {
        return Ok(EntitySourceResponse {
            iri: iri.to_string(),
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
    let s = ent.start_line.unwrap_or(1).max(1) as usize;
    let hl_start = s.min(total_lines);
    let e = ent.end_line.unwrap_or(hl_start as u32).max(hl_start as u32) as usize;
    let hl_end = e.min(total_lines);

    let slice_start = hl_start.saturating_sub(2).max(1);
    let mut slice_end = (hl_end + 2).min(total_lines);
    let mut truncated = false;
    if slice_end.saturating_sub(slice_start) + 1 > MAX_PORTAL_SNIPPET_LINES {
        slice_end = slice_start + MAX_PORTAL_SNIPPET_LINES - 1;
        truncated = true;
    }

    Ok(EntitySourceResponse {
        iri: iri.to_string(),
        repo_path: ent.repo_path.clone(),
        language: ent.language.clone(),
        start_line: slice_start as u32,
        end_line: slice_end as u32,
        highlight_start_line: hl_start as u32,
        highlight_end_line: hl_end as u32,
        snippet: lines[slice_start - 1..slice_end].join("\n"),
        truncated,
    })
}

pub(crate) fn resolve_repo_name(worktree_root: &Path) -> String {
    let config_path = worktree_root.join(".grafr/config.toml");
    if let Ok(raw) = fs::read_to_string(config_path)
        && let Some(name) = raw.lines().find_map(|line| {
            let trimmed = line.trim();
            let rest = trimmed.strip_prefix("name")?.trim_start();
            let val = rest.strip_prefix('=')?.trim();
            let unquoted = val.trim_matches('"').trim_matches('\'').trim();
            (!unquoted.is_empty()).then(|| unquoted.to_string())
        })
    {
        return name;
    }
    worktree_root
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("repository")
        .to_string()
}

pub(crate) fn resolve_short_commit_sha(worktree_root: &Path) -> String {
    let out = Command::new("git")
        .current_dir(worktree_root)
        .args(["rev-parse", "--short", "HEAD"])
        .output();
    match out {
        Ok(o) if o.status.success() => {
            let sha = String::from_utf8_lossy(&o.stdout).trim().to_string();
            if sha.is_empty() {
                "HEAD".to_string()
            } else {
                sha
            }
        }
        _ => "HEAD".to_string(),
    }
}

fn current_utc_iso8601() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let sec = rem % 60;

    // Howard Hinnant's civil-from-days algorithm (UTC).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}Z")
}

/// Escapes JSON text for safe embedding inside HTML `<script>` blocks, preventing `</script>`
/// breakout / XSS and JS line-separator syntax errors.
pub fn escape_json_for_inline_script(json: &str) -> String {
    let mut out = String::with_capacity(json.len() + 32);
    for ch in json.chars() {
        match ch {
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            _ => out.push(ch),
        }
    }
    out
}

/// Packages a `StaticPortalSnapshot` with the embedded Studio SPA assets into either an
/// offline directory bundle (`single_file == false`) or a single self-contained `.html` file
/// (`single_file == true`) with zero external network or CDN dependencies.
pub fn export_html_portal(
    snapshot: &StaticPortalSnapshot,
    out_path: &Path,
    single_file: bool,
) -> Result<(), String> {
    if snapshot.redacted {
        let serialized_check = serde_json::to_string(snapshot).map_err(|e| e.to_string())?;
        let samples = [serialized_check.as_str()];
        let candidate = RedactionCandidate {
            has_source_snippets: !snapshot.source_snippets.is_empty(),
            has_abs_host_paths: false,
            has_daemon_tokens: false,
            raw_text_samples: &samples,
        };
        if !is_redacted_snapshot_clean(&candidate)
            || snapshot.entities.iter().any(|e| e.signature.is_some())
        {
            return Err(
                "refusing to write unredacted fields in redacted portal export".to_string(),
            );
        }
    }

    let compact_json = serde_json::to_string(snapshot).map_err(|e| e.to_string())?;
    let escaped_inline_json = escape_json_for_inline_script(&compact_json);
    let snapshot_script =
        format!("<script>window.__GRAFR_STATIC_SNAPSHOT__ = {escaped_inline_json};</script>");

    if !single_file {
        fs::create_dir_all(out_path)
            .map_err(|e| format!("create portal output directory {}: {e}", out_path.display()))?;

        let pretty_json = serde_json::to_string_pretty(snapshot).map_err(|e| e.to_string())?;
        fs::write(
            out_path.join("grafr-snapshot.json"),
            format!("{pretty_json}\n"),
        )
        .map_err(|e| format!("write grafr-snapshot.json: {e}"))?;

        for (rel_path, bytes) in iter_embedded_spa_assets() {
            let target = out_path.join(rel_path);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            if rel_path == "index.html" {
                let raw_html = std::str::from_utf8(bytes)
                    .map_err(|e| format!("embedded index.html is not UTF-8: {e}"))?;
                let relative_html = raw_html
                    .replace("\"/assets/", "\"./assets/")
                    .replace("'/assets/", "'./assets/");
                let injected = inject_before_head_close(&relative_html, &snapshot_script);
                fs::write(&target, injected)
                    .map_err(|e| format!("write {}: {e}", target.display()))?;
            } else {
                fs::write(&target, bytes)
                    .map_err(|e| format!("write {}: {e}", target.display()))?;
            }
        }
        return Ok(());
    }

    // Single-file offline HTML mode
    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }

    let assets: Vec<(&'static str, &'static [u8])> = iter_embedded_spa_assets().collect();
    let index_bytes = assets
        .iter()
        .find(|(p, _)| *p == "index.html")
        .map(|(_, b)| *b)
        .ok_or_else(|| "embedded Studio index.html not found".to_string())?;
    let raw_html = std::str::from_utf8(index_bytes)
        .map_err(|e| format!("embedded index.html is not UTF-8: {e}"))?;

    let js_assets: Vec<(&'static str, &'static [u8])> = assets
        .iter()
        .copied()
        .filter(|(p, _)| {
            let is_js = p.ends_with(".js") || p.ends_with(".mjs");
            let fname = p.rsplit('/').next().unwrap_or(*p);
            is_js && !fname.starts_with("elkWorker-")
        })
        .collect();
    let js_filenames: Vec<&'static str> = js_assets
        .iter()
        .map(|(p, _)| p.rsplit('/').next().unwrap_or(*p))
        .collect();

    let entry_rel = extract_entry_script_rel(raw_html).unwrap_or_else(|| {
        js_assets
            .iter()
            .find(|(p, _)| p.starts_with("assets/index-"))
            .map(|(p, _)| (*p).to_string())
            .unwrap_or_else(|| js_assets[0].0.to_string())
    });

    let mut import_map: BTreeMap<String, String> = BTreeMap::new();
    for (rel_path, bytes) in &js_assets {
        let js_text = std::str::from_utf8(bytes)
            .map_err(|e| format!("embedded JS asset '{rel_path}' is not UTF-8: {e}"))?;
        let preloaded = neutralize_vite_preload_deps(js_text);
        let rewritten = rewrite_js_relative_chunk_imports(&preloaded, &js_filenames);
        let b64 = encode_base64(rewritten.as_bytes());
        let data_url = format!("data:text/javascript;base64,{b64}");
        let fname = rel_path.rsplit('/').next().unwrap_or(rel_path);
        import_map.insert(format!("grafr-chunk/{fname}"), data_url);
    }

    let importmap_json = serde_json::to_string(&serde_json::json!({
        "imports": import_map,
    }))
    .map_err(|e| e.to_string())?;
    let escaped_importmap = escape_json_for_inline_script(&importmap_json);
    let importmap_tag = format!("<script type=\"importmap\">{escaped_importmap}</script>");

    let mut inline_styles = String::new();
    for (rel_path, bytes) in &assets {
        if rel_path.ends_with(".css") {
            let css = std::str::from_utf8(bytes)
                .map_err(|e| format!("embedded CSS asset '{rel_path}' is not UTF-8: {e}"))?;
            let safe_css = css.replace("</style", "\\3c/style");
            inline_styles.push_str("<style data-grafr-asset=\"");
            inline_styles.push_str(rel_path);
            inline_styles.push_str("\">");
            inline_styles.push_str(&safe_css);
            inline_styles.push_str("</style>\n");
        }
    }

    let stripped = strip_external_asset_tags(raw_html);
    let head_payload = format!("{snapshot_script}\n{inline_styles}{importmap_tag}");
    let with_head = inject_before_head_close(&stripped, &head_payload);
    let entry_fname = entry_rel.rsplit('/').next().unwrap_or(&entry_rel);
    let entry_script =
        format!("<script type=\"module\">import \"grafr-chunk/{entry_fname}\";</script>");
    let final_html = inject_before_body_close(&with_head, &entry_script);

    fs::write(out_path, final_html)
        .map_err(|e| format!("write single-file portal {}: {e}", out_path.display()))?;
    Ok(())
}

fn inject_before_head_close(html: &str, snippet: &str) -> String {
    if let Some(idx) = html.to_ascii_lowercase().find("</head>") {
        let mut out = String::with_capacity(html.len() + snippet.len() + 8);
        out.push_str(&html[..idx]);
        out.push_str(snippet);
        out.push('\n');
        out.push_str(&html[idx..]);
        out
    } else {
        format!("{snippet}\n{html}")
    }
}

fn inject_before_body_close(html: &str, snippet: &str) -> String {
    if let Some(idx) = html.to_ascii_lowercase().rfind("</body>") {
        let mut out = String::with_capacity(html.len() + snippet.len() + 8);
        out.push_str(&html[..idx]);
        out.push_str(snippet);
        out.push('\n');
        out.push_str(&html[idx..]);
        out
    } else {
        format!("{html}\n{snippet}\n")
    }
}

fn extract_entry_script_rel(html: &str) -> Option<String> {
    for seg in html.split('<') {
        let lower = seg.trim_start().to_ascii_lowercase();
        if lower.starts_with("script")
            && lower.contains("type=\"module\"")
            && let Some(pos) = seg.find("src=\"")
        {
            let rest = &seg[pos + 5..];
            if let Some(end) = rest.find('"') {
                return Some(rest[..end].trim_start_matches('/').to_string());
            }
        }
    }
    None
}

fn strip_external_asset_tags(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    for line in html.lines() {
        let trimmed = line.trim().to_ascii_lowercase();
        let is_ext_script = trimmed.starts_with("<script") && trimmed.contains("src=");
        let is_ext_link = trimmed.starts_with("<link")
            && (trimmed.contains("rel=\"stylesheet\"")
                || trimmed.contains("rel=\"modulepreload\""));
        if is_ext_script || is_ext_link {
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

fn neutralize_vite_preload_deps(js: &str) -> String {
    const MARKER: &str = "const __vite__mapDeps=";
    const ARRAY_PREFIX: &str = "m.f||(m.f=[";
    let Some(decl_pos) = js.find(MARKER) else {
        return js.to_string();
    };
    let search_from = &js[decl_pos..];
    let Some(rel_arr_pos) = search_from.find(ARRAY_PREFIX) else {
        return js.to_string();
    };
    let arr_open_idx = decl_pos + rel_arr_pos + ARRAY_PREFIX.len() - 1;
    let Some(rel_close) = js[arr_open_idx..].find(']') else {
        return js.to_string();
    };
    let arr_close_idx = arr_open_idx + rel_close;
    let mut out = String::with_capacity(js.len());
    out.push_str(&js[..arr_open_idx + 1]);
    out.push_str(&js[arr_close_idx..]);
    out
}

fn rewrite_js_relative_chunk_imports(js: &str, filenames: &[&str]) -> String {
    let mut out = js.to_string();
    for fname in filenames {
        for quote in ['"', '\'', '`'] {
            let from = format!("{quote}./{fname}{quote}");
            let to = format!("{quote}grafr-chunk/{fname}{quote}");
            if out.contains(&from) {
                out = out.replace(&from, &to);
            }
        }
    }
    out
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let mut i = 0;
    while i + 3 <= input.len() {
        let n = ((input[i] as u32) << 16) | ((input[i + 1] as u32) << 8) | (input[i + 2] as u32);
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        out.push(TABLE[(n & 0x3f) as usize] as char);
        i += 3;
    }
    let rem = input.len() - i;
    if rem == 1 {
        let n = (input[i] as u32) << 16;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push('=');
        out.push('=');
    } else if rem == 2 {
        let n = ((input[i] as u32) << 16) | ((input[i + 1] as u32) << 8);
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        out.push('=');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_json_for_inline_script_neutralizes_script_breakout_and_line_separators() {
        let raw = r#"{"doc":"hello </script><script>alert(1)</script> & \u2028\u2029"}"#;
        let with_sep = format!("a\u{2028}b\u{2029}{raw}");
        let escaped = escape_json_for_inline_script(&with_sep);
        assert!(!escaped.contains("</script>"));
        assert!(!escaped.contains('<'));
        assert!(!escaped.contains('>'));
        assert!(!escaped.contains('&'));
        assert!(!escaped.contains('\u{2028}'));
        assert!(!escaped.contains('\u{2029}'));
        assert!(escaped.contains("\\u003c/script\\u003e"));
        assert!(escaped.contains("\\u0026"));
        assert!(escaped.contains("\\u2028"));
        assert!(escaped.contains("\\u2029"));
    }

    #[test]
    fn base64_encoding_matches_rfc4648_vectors() {
        assert_eq!(encode_base64(b""), "");
        assert_eq!(encode_base64(b"f"), "Zg==");
        assert_eq!(encode_base64(b"fo"), "Zm8=");
        assert_eq!(encode_base64(b"foo"), "Zm9v");
        assert_eq!(encode_base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn sanitize_redacted_prose_cleans_daemon_paths_bearer_tokens_and_host_paths() {
        let root = Path::new("/tmp/grafr-demo-wt");
        let input = "Reads .grafr/daemon.json and .grafr/daemon.sock using Authorization: Bearer tok123 or bearer tokens from /home/dev/secret/path and /Users/alice/repo and C:\\Users\\bob\\app (src/home/mod.rs stays).";
        let sanitized = sanitize_redacted_prose(input, root);
        assert!(sanitized.contains("[redacted-daemon-path]"));
        assert!(sanitized.contains("[redacted-bearer]"));
        assert!(sanitized.contains("[redacted-path]"));
        assert!(sanitized.contains("src/home/mod.rs"));
        assert!(!contains_sensitive_path_or_secret(&sanitized));
    }

    #[test]
    fn neutralize_vite_preload_deps_clears_only_map_deps_array() {
        let js = r#"const other=["assets/keep.js"];const __vite__mapDeps=(i,m=__vite__mapDeps,d=(m.f||(m.f=["assets/elk.bundled-123.js","assets/a.js"])))=>i.map(i=>d[i]);const after=["keep"];"#;
        let out = neutralize_vite_preload_deps(js);
        assert!(out.contains(r#"const other=["assets/keep.js"];"#));
        assert!(out.contains(r#"m.f||(m.f=[])"#));
        assert!(out.contains(r#"const after=["keep"];"#));
        assert!(!out.contains("assets/elk.bundled-123.js"));

        let unrelated = r#"const x=(m.f||(m.f=["keep"]));"#;
        assert_eq!(neutralize_vite_preload_deps(unrelated), unrelated);
    }

    #[test]
    fn single_file_portal_excludes_elk_worker_and_deduplicates_importmap() {
        let snap = StaticPortalSnapshot {
            schema_version: PORTAL_SNAPSHOT_SCHEMA_VERSION.to_string(),
            redacted: true,
            repo_name: "demo".to_string(),
            commit_sha: "abc1234".to_string(),
            generated_at: "2026-12-29T00:00:00Z".to_string(),
            executive_summary: ExecutiveSummary {
                repo_name: "demo".to_string(),
                commit_sha: "abc1234".to_string(),
                generated_at: "2026-12-29T00:00:00Z".to_string(),
                language_breakdown: BTreeMap::new(),
                total_capabilities: 0,
                total_modules: 0,
                total_entities: 0,
                total_endpoints: 0,
                total_datastores: 0,
                curation_coverage: CurationCoverageSummary {
                    curated: 0,
                    inferred: 0,
                    unmapped: 0,
                },
                guardrail_count: 0,
                shacl_violation_count: 0,
                test_traceability: TestTraceabilitySummary {
                    endpoints_with_tests: 0,
                    total_endpoints: 0,
                    coverage_percentage: 0,
                },
                edge_confidence: EdgeConfidenceSummary::default(),
            },
            concepts: Vec::new(),
            modules: Vec::new(),
            entities: Vec::new(),
            external_symbols: Vec::new(),
            relations: Vec::new(),
            contracts: Vec::new(),
            data_access_matrix: Vec::new(),
            vendor_footprint: Vec::new(),
            guardrails: Vec::new(),
            active_plan_brief: None,
            source_snippets: BTreeMap::new(),
        };

        let out_file = std::env::temp_dir().join(format!(
            "grafr-single-file-portal-test-{}.html",
            std::process::id()
        ));
        export_html_portal(&snap, &out_file, true).expect("export single-file portal");
        let html = fs::read_to_string(&out_file).expect("read portal.html");
        let _ = fs::remove_file(&out_file);

        let map_marker = "<script type=\"importmap\">";
        let start = html.find(map_marker).expect("importmap tag") + map_marker.len();
        let end = start + html[start..].find("</script>").expect("importmap close");
        let importmap: serde_json::Value =
            serde_json::from_str(&html[start..end]).expect("parse importmap JSON");
        let imports = importmap["imports"].as_object().expect("imports object");

        assert!(!imports.is_empty());
        assert!(
            imports
                .keys()
                .all(|k| k.starts_with("grafr-chunk/") && !k.contains("elkWorker-")),
            "expected deduplicated grafr-chunk/* keys with zero elkWorker entries: {:?}",
            imports.keys().collect::<Vec<_>>()
        );
        let values: BTreeSet<&str> = imports.values().filter_map(|v| v.as_str()).collect();
        assert_eq!(
            values.len(),
            imports.len(),
            "each JS chunk data URL should appear once in the importmap"
        );
    }
}
