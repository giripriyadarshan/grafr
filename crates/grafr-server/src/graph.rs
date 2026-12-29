//! Three-level `<150`-item deterministic C4 hierarchical graph slices
//! (`GET /api/v1/graph/hierarchy`) and shared multi-graph badge/violation snapshot.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::{
    Json,
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use grafr_core::daemon::server::DaemonHandle;
use grafr_core::iri::{
    GR_NAMESPACE, GraphKind, PROV_NAMESPACE, RDF_TYPE_IRI, RDFS_NAMESPACE, SKOS_NAMESPACE,
    code_entity_iri, domain_concept_iri, module_iri, normalize_repo_path,
};
use grafr_core::rdf::parse_canonical_turtle;
use grafr_core::store::GraphGenerations;
use grafr_mcp::context::ArchitecturalInvariantSummary;
use grafr_verify::plan::{
    EvaluatedPlanOperation, PlanOperationKind, PlanStatusReport, evaluate_change_plan_from_triples,
};
use grafr_verify::report::ShaclViolation;
use grafr_verify::shacl_gate::{
    filter_and_normalize_actual_relations, run_shacl_validation_triples,
};
use oxrdf::{NamedOrBlankNode, Term, Triple};
use serde::{Deserialize, Serialize};

use crate::ServerState;

/// Strict upper bound on `nodes.len() + edges.len()` so every C4 hierarchy response stays `< 150`.
pub const MAX_VISIBLE_ITEMS: usize = 149;
const MAX_VISIBLE_NODES_WHEN_TRUNCATED: usize = 70;

fn default_true() -> bool {
    true
}

#[derive(Debug, Default, Deserialize)]
pub struct HierarchyQueryParams {
    #[serde(default)]
    pub level: Option<String>,
    #[serde(default)]
    pub parent: Option<String>,
    #[serde(default)]
    pub lens: Option<String>,
    #[serde(default)]
    pub include_heuristic: bool,
    #[serde(default)]
    pub include_utilities: bool,
    #[serde(default)]
    pub include_tests: bool,
    #[serde(default = "default_true")]
    pub include_neighbors: bool,
    #[serde(default)]
    pub auto_unwrap_single_root: bool,
    #[serde(default)]
    pub focus: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum C4Level {
    Level1,
    Level2,
    Level3,
}

impl C4Level {
    pub fn parse(raw: Option<&str>) -> Result<Self, String> {
        let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(Self::Level1);
        };
        match s.to_ascii_lowercase().as_str() {
            "1" | "l1" | "concept" | "concepts" | "domain" | "cluster" | "clusters" => {
                Ok(Self::Level1)
            }
            "2" | "l2" | "module" | "modules" | "container" | "containers" => Ok(Self::Level2),
            "3" | "l3" | "entity" | "entities" | "symbol" | "symbols" | "component" => {
                Ok(Self::Level3)
            }
            other => Err(format!(
                "invalid hierarchy `level` '{other}'; expected 1, 2, or 3 (or domain/module/entity)"
            )),
        }
    }

    pub const fn as_u8(self) -> u8 {
        match self {
            Self::Level1 => 1,
            Self::Level2 => 2,
            Self::Level3 => 3,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HierarchyLens {
    Domain,
    Role,
    Contract,
}

impl HierarchyLens {
    pub fn parse(raw: Option<&str>) -> Result<Self, String> {
        let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(Self::Domain);
        };
        match s.to_ascii_lowercase().as_str() {
            "domain" | "concept" => Ok(Self::Domain),
            "role" | "layer" | "roles" | "layers" => Ok(Self::Role),
            "contract" | "contracts" | "seam" => Ok(Self::Contract),
            other => Err(format!(
                "invalid hierarchy `lens` '{other}'; expected domain, role, or contract"
            )),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Domain => "domain",
            Self::Role => "role",
            Self::Contract => "contract",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HierarchyNode {
    pub id: String,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entity_kind: Option<String>,
    pub label: String,
    pub display_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary_source: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub has_child_concepts: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub broader_concepts: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_line: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_line: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub drilldown_parent: Option<String>,
    #[serde(default)]
    pub in_parent_scope: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub has_parse_error: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub visibility: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interface_fingerprint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub curation_state: Option<String>,
    #[serde(default)]
    pub member_module_count: usize,
    #[serde(default)]
    pub member_entity_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub architectural_roles: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub domain_concepts: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contract_keys: Vec<String>,
    #[serde(default)]
    pub linked_test_count: usize,
    pub badges: Vec<String>,
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HierarchyEdge {
    pub id: String,
    pub source: String,
    pub target: String,
    pub kind: String,
    pub confidence: String,
    pub weight: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contract_keys: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HierarchyResponse {
    pub level: u8,
    pub lens: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focus: Option<String>,
    pub include_heuristic: bool,
    pub include_utilities: bool,
    #[serde(default)]
    pub include_tests: bool,
    pub total_visible_items: usize,
    pub truncated: bool,
    pub hidden_node_count: usize,
    pub hidden_edge_count: usize,
    pub filtered_utility_count: usize,
    #[serde(default)]
    pub filtered_test_count: usize,
    #[serde(default)]
    pub behavioral_failed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unwrapped_root_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unwrapped_root_label: Option<String>,
    pub nodes: Vec<HierarchyNode>,
    pub edges: Vec<HierarchyEdge>,
}

const MAX_SHACL_CACHE_ENTRIES: usize = 32;

#[derive(Debug, Clone)]
struct CachedShaclEntry {
    last_used_seq: u64,
    violations: Vec<ShaclViolation>,
}

static SHACL_VIOLATION_CACHE: OnceLock<Mutex<BTreeMap<[u8; 32], CachedShaclEntry>>> =
    OnceLock::new();
static SHACL_WORKTREE_STATS: OnceLock<Mutex<BTreeMap<PathBuf, (u64, u64)>>> = OnceLock::new();
static SHACL_CACHE_SEQ: AtomicU64 = AtomicU64::new(1);
static SHACL_CACHE_HITS: AtomicU64 = AtomicU64::new(0);
static SHACL_CACHE_MISSES: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShaclCacheStats {
    pub hits: u64,
    pub misses: u64,
    pub entries: usize,
}

pub fn shacl_cache_stats() -> ShaclCacheStats {
    let entries = SHACL_VIOLATION_CACHE
        .get()
        .map(|m| m.lock().unwrap_or_else(|p| p.into_inner()).len())
        .unwrap_or(0);
    ShaclCacheStats {
        hits: SHACL_CACHE_HITS.load(Ordering::Relaxed),
        misses: SHACL_CACHE_MISSES.load(Ordering::Relaxed),
        entries,
    }
}

pub fn shacl_cache_stats_for_worktree(worktree_root: &Path) -> ShaclCacheStats {
    let canonical_root =
        fs::canonicalize(worktree_root).unwrap_or_else(|_| worktree_root.to_path_buf());
    let (hits, misses) = SHACL_WORKTREE_STATS
        .get()
        .and_then(|m| {
            m.lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(&canonical_root)
                .copied()
        })
        .unwrap_or((0, 0));
    let entries = SHACL_VIOLATION_CACHE
        .get()
        .map(|m| m.lock().unwrap_or_else(|p| p.into_inner()).len())
        .unwrap_or(0);
    ShaclCacheStats {
        hits,
        misses,
        entries,
    }
}

fn record_worktree_cache_stat(canonical_root: &Path, is_hit: bool) {
    let stats_map = SHACL_WORKTREE_STATS.get_or_init(|| Mutex::new(BTreeMap::new()));
    let mut guard = stats_map.lock().unwrap_or_else(|p| p.into_inner());
    let entry = guard.entry(canonical_root.to_path_buf()).or_insert((0, 0));
    if is_hit {
        entry.0 += 1;
    } else {
        entry.1 += 1;
    }
}

pub async fn get_hierarchy(
    State(state): State<ServerState>,
    Query(params): Query<HierarchyQueryParams>,
) -> Response {
    let level = match C4Level::parse(params.level.as_deref()) {
        Ok(l) => l,
        Err(msg) => return bad_request(&msg),
    };
    let lens = match HierarchyLens::parse(params.lens.as_deref()) {
        Ok(l) => l,
        Err(msg) => return bad_request(&msg),
    };

    let handle = state.handle.clone();
    let cache = Arc::clone(&state.snapshot_cache);
    let res = tokio::task::spawn_blocking(move || {
        let snap = cache.get_or_load(&handle, params.include_heuristic)?;
        Ok::<HierarchyResponse, String>(build_hierarchy_slice(&snap, level, lens, &params))
    })
    .await;

    match res {
        Ok(Ok(report)) => (StatusCode::OK, Json(report)).into_response(),
        Ok(Err(err)) => bad_request(&err),
        Err(join_err) => internal_error(&join_err.to_string()),
    }
}

pub(crate) fn bad_request(msg: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(serde_json::json!({ "error": msg })),
    )
        .into_response()
}

pub(crate) fn internal_error(msg: &str) -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(serde_json::json!({ "error": msg })),
    )
        .into_response()
}

#[derive(Debug, Clone, Default)]
pub(crate) struct ConceptRecord {
    pub pref_label: String,
    pub alt_labels: Vec<String>,
    pub definition: Option<String>,
    pub broader_iris: Vec<String>,
    pub curation_state: String,
}

#[derive(Debug, Clone)]
pub(crate) struct BindingRecord {
    pub binding_iri: String,
    pub subject_entity: String,
    pub concept_iri: String,
    pub curation_state: String,
    pub drift_state: String,
    pub interface_fingerprint: String,
    pub attributed_to: Option<String>,
    pub rationale: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct EntityRecord {
    pub iri: String,
    pub entity_kind: String,
    pub repo_path: String,
    pub qualified_name: String,
    pub language: String,
    pub visibility: String,
    pub signature: String,
    pub interface_fingerprint: String,
    pub doc_summary: Option<String>,
    pub start_line: Option<u32>,
    pub end_line: Option<u32>,
    pub has_parse_error: bool,
    pub is_test_entity: bool,
    pub roles: BTreeSet<String>,
    pub contract_keys: BTreeSet<String>,
    pub enclosing_module: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct ExternalSymbolRecord {
    pub package_iri: String,
    pub ecosystem: String,
    pub package_name: String,
    pub qualified_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct StructuralEdgeRecord {
    pub source_iri: String,
    pub target_iri: String,
    pub kind: String,
    pub confidence: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct ContractEdgeRecord {
    pub source_iri: String,
    pub target_iri: String,
    pub contract_keys: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SnapshotCacheKey {
    generations: GraphGenerations,
    verification_gen: u64,
    shapes_stamp: [u8; 32],
    include_heuristic: bool,
}

type SnapshotSlot = RwLock<Option<(SnapshotCacheKey, Arc<WorkspaceGraphSnapshot>)>>;
type InvariantsCacheEntry = ([u8; 32], Arc<Vec<ArchitecturalInvariantSummary>>);

/// Per-worktree cache of parsed multi-graph snapshots and SHACL architectural invariants,
/// keyed by monotonic `GraphGenerations`, `verification_generation`, and `.grafr/shapes/*.ttl`
/// stamp with per-slot singleflight builds.
pub struct WorkspaceSnapshotCache {
    slots: [SnapshotSlot; 2],
    build_locks: [Mutex<()>; 2],
    invariants_cache: RwLock<Option<InvariantsCacheEntry>>,
    canonical_root_cache: OnceLock<(PathBuf, PathBuf)>,
}

impl Default for WorkspaceSnapshotCache {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkspaceSnapshotCache {
    pub fn new() -> Self {
        Self {
            slots: [RwLock::new(None), RwLock::new(None)],
            build_locks: [Mutex::new(()), Mutex::new(())],
            invariants_cache: RwLock::new(None),
            canonical_root_cache: OnceLock::new(),
        }
    }

    fn canonical_root_for(&self, worktree_root: &Path) -> PathBuf {
        if let Some((raw, canon)) = self.canonical_root_cache.get()
            && raw == worktree_root
        {
            return canon.clone();
        }
        let canon = fs::canonicalize(worktree_root).unwrap_or_else(|_| worktree_root.to_path_buf());
        let _ = self
            .canonical_root_cache
            .set((worktree_root.to_path_buf(), canon.clone()));
        canon
    }

    pub fn get_or_load_invariants(
        &self,
        worktree_root: &Path,
    ) -> Result<Arc<Vec<ArchitecturalInvariantSummary>>, String> {
        let shape_paths = collect_shape_ttl_files(&worktree_root.join(".grafr/shapes"))?;
        let shapes_stamp = compute_shapes_stamp(worktree_root, &shape_paths)?;
        if let Some((cached_stamp, invs)) = self
            .invariants_cache
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            && *cached_stamp == shapes_stamp
        {
            return Ok(Arc::clone(invs));
        }
        let invs = Arc::new(crate::explore::load_worktree_invariants(worktree_root)?);
        *self
            .invariants_cache
            .write()
            .unwrap_or_else(|p| p.into_inner()) = Some((shapes_stamp, Arc::clone(&invs)));
        Ok(invs)
    }

    pub(crate) fn get_or_load(
        &self,
        handle: &DaemonHandle,
        include_heuristic: bool,
    ) -> Result<Arc<WorkspaceGraphSnapshot>, String> {
        let idx = usize::from(include_heuristic);
        let root = handle.worktree_root();
        let shape_paths = collect_shape_ttl_files(&root.join(".grafr/shapes"))?;
        let shapes_stamp = compute_shapes_stamp(root, &shape_paths)?;
        let canonical_root = self.canonical_root_for(root);

        let (generations, verification_gen) = handle.with_store_read(true, |store| {
            Ok((store.graph_generations(), handle.verification_generation()))
        })?;
        let key = SnapshotCacheKey {
            generations,
            verification_gen,
            shapes_stamp,
            include_heuristic,
        };
        if let Some((cached_key, snap)) = self.slots[idx]
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            && *cached_key == key
        {
            SHACL_CACHE_HITS.fetch_add(1, Ordering::Relaxed);
            record_worktree_cache_stat(&canonical_root, true);
            return Ok(Arc::clone(snap));
        }

        let _build_guard = self.build_locks[idx]
            .lock()
            .unwrap_or_else(|p| p.into_inner());

        let shape_paths = collect_shape_ttl_files(&root.join(".grafr/shapes"))?;
        let shapes_stamp = compute_shapes_stamp(root, &shape_paths)?;

        // Fast re-check after acquiring the singleflight build lock.
        let (recheck_gen, recheck_vgen) = handle.with_store_read(true, |store| {
            Ok((store.graph_generations(), handle.verification_generation()))
        })?;
        let recheck_key = SnapshotCacheKey {
            generations: recheck_gen,
            verification_gen: recheck_vgen,
            shapes_stamp,
            include_heuristic,
        };
        if let Some((cached_key, snap)) = self.slots[idx]
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            && *cached_key == recheck_key
        {
            SHACL_CACHE_HITS.fetch_add(1, Ordering::Relaxed);
            record_worktree_cache_stat(&canonical_root, true);
            return Ok(Arc::clone(snap));
        }

        let (
            generations,
            cached_actual_digest,
            verification_gen,
            cached_verify,
            ontology_triples,
            vocab_triples,
            semantic_triples,
            actual_triples,
            desired_triples,
        ) = handle.with_store_read(true, |store| {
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
            let (vgen, cverify) = loop {
                let g1 = handle.verification_generation();
                let cv = handle.cached_verification();
                let g2 = handle.verification_generation();
                if g1 == g2 {
                    break (g1, cv);
                }
            };
            Ok((
                store.graph_generations(),
                store.cached_actual_quads_digest(),
                vgen,
                cverify,
                collect(GraphKind::Ontology)?,
                collect(GraphKind::Vocabulary)?,
                collect(GraphKind::Semantic)?,
                collect(GraphKind::Actual)?,
                collect(GraphKind::Desired)?,
            ))
        })?;

        let shacl_violations = load_or_compute_shacl_violations(
            root,
            &canonical_root,
            &ontology_triples,
            &vocab_triples,
            &semantic_triples,
            &actual_triples,
            cached_actual_digest,
            &shape_paths,
            shapes_stamp,
        )?;
        let behavioral_failed = cached_verify.ran && !cached_verify.behavioral_passed;

        let snap = Arc::new(WorkspaceGraphSnapshot::from_triples(
            root,
            &vocab_triples,
            &semantic_triples,
            &actual_triples,
            &desired_triples,
            include_heuristic,
            shacl_violations,
            &cached_verify.failed_focus_nodes,
            behavioral_failed,
        ));

        let final_key = SnapshotCacheKey {
            generations,
            verification_gen,
            shapes_stamp,
            include_heuristic,
        };
        *self.slots[idx].write().unwrap_or_else(|p| p.into_inner()) =
            Some((final_key, Arc::clone(&snap)));
        Ok(snap)
    }
}

pub(crate) struct WorkspaceGraphSnapshot {
    pub concepts: BTreeMap<String, ConceptRecord>,
    pub bindings_by_entity: BTreeMap<String, Vec<BindingRecord>>,
    pub entities_by_concept: BTreeMap<String, BTreeSet<String>>,
    pub concept_children: BTreeMap<String, BTreeSet<String>>,
    pub concept_descendants: HashMap<String, BTreeSet<String>>,
    pub concept_member_counts: HashMap<String, (usize, usize)>,
    pub entities: BTreeMap<String, EntityRecord>,
    pub modules: BTreeSet<String>,
    pub module_children: BTreeMap<String, BTreeSet<String>>,
    pub external_symbols: BTreeMap<String, ExternalSymbolRecord>,
    pub external_packages: BTreeMap<String, (String, String, usize)>,
    pub structural_edges: Vec<StructuralEdgeRecord>,
    pub contract_edges: Vec<ContractEdgeRecord>,
    pub verifies_by_target: BTreeMap<String, BTreeSet<String>>,
    pub outbound_edge_counts: HashMap<String, usize>,
    pub outbound_struct_adj: HashMap<String, Vec<usize>>,
    pub inbound_struct_adj: HashMap<String, Vec<usize>>,
    pub outbound_contract_adj: HashMap<String, Vec<usize>>,
    pub inbound_contract_adj: HashMap<String, Vec<usize>>,
    pub plan_status: PlanStatusReport,
    pub shacl_violations: Vec<ShaclViolation>,
    pub entity_badges: BTreeMap<String, BTreeSet<String>>,
    pub module_badges: BTreeMap<String, BTreeSet<String>>,
    pub concept_badges: BTreeMap<String, BTreeSet<String>>,
    pub utility_modules: BTreeSet<String>,
    pub utility_entities: BTreeSet<String>,
    pub behavioral_failed: bool,
}

impl WorkspaceGraphSnapshot {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn from_triples(
        _worktree_root: &Path,
        vocab_triples: &[Triple],
        semantic_triples: &[Triple],
        actual_triples: &[Triple],
        desired_triples: &[Triple],
        include_heuristic: bool,
        shacl_violations: Vec<ShaclViolation>,
        cached_failed_nodes: &BTreeSet<String>,
        behavioral_failed: bool,
    ) -> Self {
        let concepts = parse_vocab_concepts(vocab_triples);
        let bindings = parse_semantic_bindings(semantic_triples);
        let mut bindings_by_entity: BTreeMap<String, Vec<BindingRecord>> = BTreeMap::new();
        let mut entities_by_concept: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for b in bindings {
            entities_by_concept
                .entry(b.concept_iri.clone())
                .or_default()
                .insert(b.subject_entity.clone());
            bindings_by_entity
                .entry(b.subject_entity.clone())
                .or_default()
                .push(b);
        }

        let (
            mut entities,
            modules,
            module_children,
            external_symbols,
            external_packages,
            structural_edges,
            contract_edges,
            verifies_by_target,
        ) = parse_actual_graph(actual_triples, include_heuristic);

        // Link each entity to its enclosing module.
        for (mod_iri, kids) in &module_children {
            for kid in kids {
                if let Some(ent) = entities.get_mut(kid) {
                    ent.enclosing_module = Some(mod_iri.clone());
                }
            }
        }
        for ent in entities.values_mut() {
            if ent.enclosing_module.is_none() {
                if ent.entity_kind == "Module" {
                    ent.enclosing_module = Some(ent.iri.clone());
                } else if let Some((mod_cand, _)) = ent.iri.split_once('#')
                    && modules.contains(mod_cand)
                {
                    ent.enclosing_module = Some(mod_cand.to_string());
                }
            }
        }

        let plan_status =
            evaluate_change_plan_from_triples(desired_triples, actual_triples, include_heuristic);

        // Compute badges across entities, modules, and concepts.
        let mut entity_badges: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut module_badges: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut concept_badges: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

        for (c_iri, c) in &concepts {
            if c.curation_state.eq_ignore_ascii_case("curated") {
                concept_badges
                    .entry(c_iri.clone())
                    .or_default()
                    .insert("curated".to_string());
            } else {
                concept_badges
                    .entry(c_iri.clone())
                    .or_default()
                    .insert("inferred".to_string());
            }
        }

        for (ent_iri, ent_bindings) in &bindings_by_entity {
            for b in ent_bindings {
                let state_badge = if b.curation_state.eq_ignore_ascii_case("curated") {
                    "curated"
                } else {
                    "inferred"
                };
                entity_badges
                    .entry(ent_iri.clone())
                    .or_default()
                    .insert(state_badge.to_string());
                concept_badges
                    .entry(b.concept_iri.clone())
                    .or_default()
                    .insert(state_badge.to_string());

                if b.drift_state.eq_ignore_ascii_case("drifted") {
                    entity_badges
                        .entry(ent_iri.clone())
                        .or_default()
                        .insert("drifted".to_string());
                    concept_badges
                        .entry(b.concept_iri.clone())
                        .or_default()
                        .insert("drifted".to_string());
                }
            }
        }

        let mark_entity_or_pattern =
            |pattern: &str,
             badge: &str,
             entities: &BTreeMap<String, EntityRecord>,
             modules: &BTreeSet<String>,
             ent_badges: &mut BTreeMap<String, BTreeSet<String>>,
             mod_badges: &mut BTreeMap<String, BTreeSet<String>>| {
                if modules.contains(pattern) {
                    mod_badges
                        .entry(pattern.to_string())
                        .or_default()
                        .insert(badge.to_string());
                }
                if entities.contains_key(pattern) {
                    ent_badges
                        .entry(pattern.to_string())
                        .or_default()
                        .insert(badge.to_string());
                }
                if !pattern.contains('#') && pattern.starts_with("urn:grafr:entity:") {
                    let slash_prefix = format!("{pattern}/");
                    for ent_iri in entities.range(slash_prefix.clone()..).map(|(k, _)| k) {
                        if !ent_iri.starts_with(&slash_prefix) {
                            break;
                        }
                        ent_badges
                            .entry(ent_iri.clone())
                            .or_default()
                            .insert(badge.to_string());
                    }
                    let hash_prefix = format!("{pattern}#");
                    for ent_iri in entities.range(hash_prefix.clone()..).map(|(k, _)| k) {
                        if !ent_iri.starts_with(&hash_prefix) {
                            break;
                        }
                        ent_badges
                            .entry(ent_iri.clone())
                            .or_default()
                            .insert(badge.to_string());
                    }
                    for mod_iri in modules.range(slash_prefix.clone()..) {
                        if !mod_iri.starts_with(&slash_prefix) {
                            break;
                        }
                        mod_badges
                            .entry(mod_iri.clone())
                            .or_default()
                            .insert(badge.to_string());
                    }
                }
            };

        // Active Change Plan operations -> `pending_change` (and `gate_failed` when unsatisfied/violated).
        for op in &plan_status.operations {
            entity_badges
                .entry(op.operation_iri.clone())
                .or_default()
                .insert("pending_change".to_string());
            if !op.satisfied {
                entity_badges
                    .entry(op.operation_iri.clone())
                    .or_default()
                    .insert("gate_failed".to_string());
            }

            if let Some(ref c_iri) = op.bound_concept {
                concept_badges
                    .entry(c_iri.clone())
                    .or_default()
                    .insert("pending_change".to_string());
                if !op.satisfied {
                    concept_badges
                        .entry(c_iri.clone())
                        .or_default()
                        .insert("gate_failed".to_string());
                }
            }

            if let Some(ref rp) = op.repo_path {
                let m_iri = module_iri(rp).as_str().to_string();
                mark_entity_or_pattern(
                    &m_iri,
                    "pending_change",
                    &entities,
                    &modules,
                    &mut entity_badges,
                    &mut module_badges,
                );
            }

            for ep in [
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
                mark_entity_or_pattern(
                    ep,
                    "pending_change",
                    &entities,
                    &modules,
                    &mut entity_badges,
                    &mut module_badges,
                );
                if !op.satisfied && op.kind != PlanOperationKind::ForbidRelation {
                    mark_entity_or_pattern(
                        ep,
                        "gate_failed",
                        &entities,
                        &modules,
                        &mut entity_badges,
                        &mut module_badges,
                    );
                }
            }

            for vr in &op.violating_relations {
                for ep in [&vr.source_iri, &vr.target_iri] {
                    mark_entity_or_pattern(
                        ep,
                        "pending_change",
                        &entities,
                        &modules,
                        &mut entity_badges,
                        &mut module_badges,
                    );
                    if !op.satisfied {
                        mark_entity_or_pattern(
                            ep,
                            "gate_failed",
                            &entities,
                            &modules,
                            &mut entity_badges,
                            &mut module_badges,
                        );
                    }
                }
            }
        }

        // SHACL violations & cached verification failure nodes -> `gate_failed`.
        for v in &shacl_violations {
            mark_entity_or_pattern(
                &v.focus_node,
                "gate_failed",
                &entities,
                &modules,
                &mut entity_badges,
                &mut module_badges,
            );
        }
        for failed_node in cached_failed_nodes {
            mark_entity_or_pattern(
                failed_node,
                "gate_failed",
                &entities,
                &modules,
                &mut entity_badges,
                &mut module_badges,
            );
        }

        // Roll up entity badges -> enclosing module & bound concepts.
        for (ent_iri, badges) in &entity_badges {
            if let Some(ent) = entities.get(ent_iri)
                && let Some(ref mod_iri) = ent.enclosing_module
            {
                let m_entry = module_badges.entry(mod_iri.clone()).or_default();
                for b in badges {
                    m_entry.insert(b.clone());
                }
            }
            if let Some(b_list) = bindings_by_entity.get(ent_iri) {
                for b_rec in b_list {
                    let c_entry = concept_badges.entry(b_rec.concept_iri.clone()).or_default();
                    for b in badges {
                        c_entry.insert(b.clone());
                    }
                }
            }
        }

        // Also roll up module-level badges (e.g. NoCircularModulesShape on a Module) to concepts bound inside that module.
        for (mod_iri, m_badges) in &module_badges {
            if let Some(kids) = module_children.get(mod_iri) {
                for kid in kids {
                    if let Some(b_list) = bindings_by_entity.get(kid) {
                        for b_rec in b_list {
                            let c_entry =
                                concept_badges.entry(b_rec.concept_iri.clone()).or_default();
                            for b in m_badges {
                                if b == "gate_failed" || b == "pending_change" || b == "drifted" {
                                    c_entry.insert(b.clone());
                                }
                            }
                        }
                    }
                }
            }
        }

        // Roll up narrower concept badges to broader parent concepts recursively (cycle-safe).
        loop {
            let mut changed = false;
            let concept_keys: Vec<String> = concepts.keys().cloned().collect();
            for c_iri in concept_keys {
                if let Some(c_rec) = concepts.get(&c_iri)
                    && let Some(c_b) = concept_badges.get(&c_iri).cloned()
                {
                    for broader in &c_rec.broader_iris {
                        if broader != &c_iri && concepts.contains_key(broader) {
                            let parent_b = concept_badges.entry(broader.clone()).or_default();
                            for badge in &c_b {
                                if parent_b.insert(badge.clone()) {
                                    changed = true;
                                }
                            }
                        }
                    }
                }
            }
            if !changed {
                break;
            }
        }

        if behavioral_failed {
            let mut any_pending_marked = false;
            for badges in entity_badges.values_mut() {
                if badges.contains("pending_change") {
                    badges.insert("gate_failed".to_string());
                    any_pending_marked = true;
                }
            }
            for badges in module_badges.values_mut() {
                if badges.contains("pending_change") {
                    badges.insert("gate_failed".to_string());
                    any_pending_marked = true;
                }
            }
            for badges in concept_badges.values_mut() {
                if badges.contains("pending_change") {
                    badges.insert("gate_failed".to_string());
                    any_pending_marked = true;
                }
            }
            if plan_status.operations.is_empty() || !any_pending_marked {
                for mod_iri in &modules {
                    module_badges
                        .entry(mod_iri.clone())
                        .or_default()
                        .insert("gate_failed".to_string());
                }
                for c_iri in concepts.keys() {
                    concept_badges
                        .entry(c_iri.clone())
                        .or_default()
                        .insert("gate_failed".to_string());
                }
            }
        }

        let (utility_modules, utility_entities) = identify_utilities(
            &entities,
            &modules,
            &module_children,
            &bindings_by_entity,
            &structural_edges,
            &entity_badges,
            &module_badges,
        );

        let mut outbound_edge_counts: HashMap<String, usize> = HashMap::new();
        let mut outbound_struct_adj: HashMap<String, Vec<usize>> = HashMap::new();
        let mut inbound_struct_adj: HashMap<String, Vec<usize>> = HashMap::new();
        for (idx, rel) in structural_edges.iter().enumerate() {
            outbound_struct_adj
                .entry(rel.source_iri.clone())
                .or_default()
                .push(idx);
            inbound_struct_adj
                .entry(rel.target_iri.clone())
                .or_default()
                .push(idx);
            *outbound_edge_counts
                .entry(rel.source_iri.clone())
                .or_default() += 1;
        }
        let mut outbound_contract_adj: HashMap<String, Vec<usize>> = HashMap::new();
        let mut inbound_contract_adj: HashMap<String, Vec<usize>> = HashMap::new();
        for (idx, ce) in contract_edges.iter().enumerate() {
            outbound_contract_adj
                .entry(ce.source_iri.clone())
                .or_default()
                .push(idx);
            inbound_contract_adj
                .entry(ce.target_iri.clone())
                .or_default()
                .push(idx);
            *outbound_edge_counts
                .entry(ce.source_iri.clone())
                .or_default() += 1;
        }

        let concept_children = build_concept_children_map(&concepts);
        let mut concept_descendants: HashMap<String, BTreeSet<String>> =
            HashMap::with_capacity(concepts.len());
        let mut concept_member_counts: HashMap<String, (usize, usize)> =
            HashMap::with_capacity(concepts.len());
        for c_iri in concepts.keys() {
            let subtree = collect_concept_descendants_inclusive(c_iri, &concept_children);
            let mut mods: HashSet<&str> = HashSet::new();
            let mut ents: HashSet<&str> = HashSet::new();
            for sub_c in &subtree {
                if let Some(bound) = entities_by_concept.get(sub_c) {
                    for ent_iri in bound {
                        ents.insert(ent_iri.as_str());
                        if let Some(m) = entities
                            .get(ent_iri)
                            .and_then(|e| e.enclosing_module.as_deref())
                        {
                            mods.insert(m);
                        }
                    }
                }
            }
            concept_member_counts.insert(c_iri.clone(), (mods.len(), ents.len()));
            concept_descendants.insert(c_iri.clone(), subtree);
        }

        Self {
            concepts,
            bindings_by_entity,
            entities_by_concept,
            concept_children,
            concept_descendants,
            concept_member_counts,
            entities,
            modules,
            module_children,
            external_symbols,
            external_packages,
            structural_edges,
            contract_edges,
            verifies_by_target,
            outbound_edge_counts,
            outbound_struct_adj,
            inbound_struct_adj,
            outbound_contract_adj,
            inbound_contract_adj,
            plan_status,
            shacl_violations,
            entity_badges,
            module_badges,
            concept_badges,
            utility_modules,
            utility_entities,
            behavioral_failed,
        }
    }

    pub(crate) fn linked_test_count_for_entity(&self, iri: &str) -> usize {
        let mut tests = BTreeSet::new();
        if let Some(direct) = self.verifies_by_target.get(iri) {
            tests.extend(direct.iter().cloned());
        }
        if let Some(kids) = self.module_children.get(iri) {
            for k in kids {
                if let Some(t) = self.verifies_by_target.get(k) {
                    tests.extend(t.iter().cloned());
                }
            }
        }
        tests.len()
    }

    pub(crate) fn linked_test_count_for_target(&self, iri: &str) -> usize {
        let mut tests = BTreeSet::new();
        if let Some(direct) = self.verifies_by_target.get(iri) {
            tests.extend(direct.iter().cloned());
        }
        if let Some(kids) = self.module_children.get(iri) {
            for k in kids {
                if let Some(t) = self.verifies_by_target.get(k) {
                    tests.extend(t.iter().cloned());
                }
            }
        }
        if let Some(subtree) = self.concept_descendants.get(iri) {
            for sub_c in subtree {
                if let Some(bound) = self.entities_by_concept.get(sub_c) {
                    for ent_iri in bound {
                        if let Some(t) = self.verifies_by_target.get(ent_iri) {
                            tests.extend(t.iter().cloned());
                        }
                        if let Some(kids) = self.module_children.get(ent_iri) {
                            for k in kids {
                                if let Some(t) = self.verifies_by_target.get(k) {
                                    tests.extend(t.iter().cloned());
                                }
                            }
                        }
                    }
                }
            }
        }
        tests.len()
    }
}

fn collect_shape_ttl_files(shapes_dir: &Path) -> Result<Vec<PathBuf>, String> {
    let mut out = Vec::new();
    if !shapes_dir.is_dir() {
        return Ok(out);
    }
    collect_ttl_recursive(shapes_dir, &mut out).map_err(|e| e.to_string())?;
    out.sort();
    Ok(out)
}

fn collect_ttl_recursive(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), std::io::Error> {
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

fn compute_shapes_stamp(worktree_root: &Path, shape_paths: &[PathBuf]) -> Result<[u8; 32], String> {
    let now = SystemTime::now();
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"grafr:shapes-stamp:v1\0");
    hasher.update(&(shape_paths.len() as u64).to_le_bytes());
    for path in shape_paths {
        let rel = path
            .strip_prefix(worktree_root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/");
        let meta = fs::metadata(path).map_err(|e| e.to_string())?;
        let modified_opt = meta.modified().ok();
        let (mtime_secs, mtime_nanos) = modified_opt
            .and_then(|ts| ts.duration_since(UNIX_EPOCH).ok())
            .map_or((0u64, 0u32), |d| (d.as_secs(), d.subsec_nanos()));
        hasher.update(&(rel.len() as u64).to_le_bytes());
        hasher.update(rel.as_bytes());
        hasher.update(&meta.len().to_le_bytes());
        hasher.update(&mtime_secs.to_le_bytes());
        hasher.update(&mtime_nanos.to_le_bytes());
        let needs_content_hash = (mtime_secs == 0 && mtime_nanos == 0)
            || match modified_opt {
                None => true,
                Some(mtime_sys) => match now.duration_since(mtime_sys) {
                    Ok(age) => age <= Duration::from_secs(2),
                    Err(_) => true,
                },
            };
        hasher.update(&[u8::from(needs_content_hash)]);
        if needs_content_hash {
            let bytes = fs::read(path).map_err(|e| e.to_string())?;
            hasher.update(blake3::hash(&bytes).as_bytes());
        }
    }
    Ok(*hasher.finalize().as_bytes())
}

fn hash_triples_multiset(triples: &[Triple]) -> [u8; 32] {
    let mut xor = [0u8; 32];
    let mut sum = [0u64; 4];
    let mut scratch = String::with_capacity(256);
    for t in triples {
        scratch.clear();
        let _ = write!(&mut scratch, "{}\0{}\0{}", t.subject, t.predicate, t.object);
        let hash = *blake3::hash(scratch.as_bytes()).as_bytes();
        for (acc, byte) in xor.iter_mut().zip(hash.iter()) {
            *acc ^= *byte;
        }
        let (chunks, _) = hash.as_chunks::<8>();
        for (lane, chunk) in sum.iter_mut().zip(chunks.iter()) {
            *lane = lane.wrapping_add(u64::from_le_bytes(*chunk));
        }
    }
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"grafr:triple-multiset:v1\0");
    hasher.update(&(triples.len() as u64).to_le_bytes());
    hasher.update(&xor);
    for lane in sum {
        hasher.update(&lane.to_le_bytes());
    }
    *hasher.finalize().as_bytes()
}

fn compute_shacl_cache_key(
    canonical_root: &Path,
    ontology_triples: &[Triple],
    vocab_triples: &[Triple],
    semantic_triples: &[Triple],
    actual_triples: &[Triple],
    cached_actual_digest: Option<[u8; 32]>,
    shapes_stamp: [u8; 32],
) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"grafr:shacl-snapshot:v2\0");

    let root_str = canonical_root.to_string_lossy();
    hasher.update(&(root_str.len() as u64).to_le_bytes());
    hasher.update(root_str.as_bytes());

    for (tag, triples) in [
        (b"ont".as_slice(), ontology_triples),
        (b"voc".as_slice(), vocab_triples),
        (b"sem".as_slice(), semantic_triples),
    ] {
        hasher.update(tag);
        hasher.update(&(triples.len() as u64).to_le_bytes());
        hasher.update(&hash_triples_multiset(triples));
    }

    hasher.update(b"act");
    hasher.update(&(actual_triples.len() as u64).to_le_bytes());
    if let Some(digest) = cached_actual_digest {
        hasher.update(&[1u8]);
        hasher.update(&digest);
    } else {
        hasher.update(&[0u8]);
        hasher.update(&hash_triples_multiset(actual_triples));
    }

    hasher.update(b"shp");
    hasher.update(&shapes_stamp);

    *hasher.finalize().as_bytes()
}

#[allow(clippy::too_many_arguments)]
fn load_or_compute_shacl_violations(
    worktree_root: &Path,
    canonical_root: &Path,
    ontology_triples: &[Triple],
    vocab_triples: &[Triple],
    semantic_triples: &[Triple],
    actual_triples: &[Triple],
    cached_actual_digest: Option<[u8; 32]>,
    shape_paths: &[PathBuf],
    shapes_stamp: [u8; 32],
) -> Result<Vec<ShaclViolation>, String> {
    let cache_key = compute_shacl_cache_key(
        canonical_root,
        ontology_triples,
        vocab_triples,
        semantic_triples,
        actual_triples,
        cached_actual_digest,
        shapes_stamp,
    );

    let cache = SHACL_VIOLATION_CACHE.get_or_init(|| Mutex::new(BTreeMap::new()));
    {
        let mut guard = cache.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(entry) = guard.get_mut(&cache_key) {
            entry.last_used_seq = SHACL_CACHE_SEQ.fetch_add(1, Ordering::Relaxed);
            SHACL_CACHE_HITS.fetch_add(1, Ordering::Relaxed);
            record_worktree_cache_stat(canonical_root, true);
            return Ok(entry.violations.clone());
        }
    }

    SHACL_CACHE_MISSES.fetch_add(1, Ordering::Relaxed);
    record_worktree_cache_stat(canonical_root, false);

    let violations = if shape_paths.is_empty() {
        Vec::new()
    } else {
        let mut all_shape_triples = Vec::new();
        for path in shape_paths {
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
            Vec::new()
        } else {
            let (normalized_actual, _filtered_heuristic_relations) =
                filter_and_normalize_actual_relations(actual_triples, false);
            let mut merged_data_triples = Vec::with_capacity(
                ontology_triples.len()
                    + vocab_triples.len()
                    + semantic_triples.len()
                    + normalized_actual.len(),
            );
            merged_data_triples.extend(ontology_triples.iter().cloned());
            merged_data_triples.extend(vocab_triples.iter().cloned());
            merged_data_triples.extend(semantic_triples.iter().cloned());
            merged_data_triples.extend(normalized_actual);

            run_shacl_validation_triples(merged_data_triples, all_shape_triples)
                .map_err(|e| e.to_string())?
        }
    };

    let mut guard = cache.lock().unwrap_or_else(|p| p.into_inner());
    if guard.len() >= MAX_SHACL_CACHE_ENTRIES
        && !guard.contains_key(&cache_key)
        && let Some(lru_key) = guard
            .iter()
            .min_by_key(|(_, entry)| entry.last_used_seq)
            .map(|(k, _)| *k)
    {
        guard.remove(&lru_key);
    }
    guard.insert(
        cache_key,
        CachedShaclEntry {
            last_used_seq: SHACL_CACHE_SEQ.fetch_add(1, Ordering::Relaxed),
            violations: violations.clone(),
        },
    );

    Ok(violations)
}

pub(crate) fn ordered_badges(set: Option<&BTreeSet<String>>) -> Vec<String> {
    let Some(s) = set else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for canonical in [
        "curated",
        "inferred",
        "pending_change",
        "drifted",
        "gate_failed",
    ] {
        if s.contains(canonical) {
            out.push(canonical.to_string());
        }
    }
    out
}

fn identify_utilities(
    entities: &BTreeMap<String, EntityRecord>,
    modules: &BTreeSet<String>,
    module_children: &BTreeMap<String, BTreeSet<String>>,
    bindings_by_entity: &BTreeMap<String, Vec<BindingRecord>>,
    structural_edges: &[StructuralEdgeRecord],
    entity_badges: &BTreeMap<String, BTreeSet<String>>,
    module_badges: &BTreeMap<String, BTreeSet<String>>,
) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut inbound_by_entity: HashMap<&str, HashSet<&str>> = HashMap::new();
    let mut outbound_in_repo_by_entity: HashMap<&str, HashSet<&str>> = HashMap::new();
    let mut inbound_by_module: HashMap<&str, HashSet<&str>> = HashMap::new();
    let mut outbound_in_repo_by_module: HashMap<&str, HashSet<&str>> = HashMap::new();

    for edge in structural_edges {
        if entities.contains_key(&edge.target_iri) {
            inbound_by_entity
                .entry(edge.target_iri.as_str())
                .or_default()
                .insert(edge.source_iri.as_str());
            outbound_in_repo_by_entity
                .entry(edge.source_iri.as_str())
                .or_default()
                .insert(edge.target_iri.as_str());
        }
        let src_mod = entities
            .get(&edge.source_iri)
            .and_then(|e| e.enclosing_module.as_deref());
        let dst_mod = entities
            .get(&edge.target_iri)
            .and_then(|e| e.enclosing_module.as_deref());
        if let (Some(sm), Some(dm)) = (src_mod, dst_mod)
            && sm != dm
        {
            inbound_by_module.entry(dm).or_default().insert(sm);
            outbound_in_repo_by_module.entry(sm).or_default().insert(dm);
        }
    }

    let has_important_badge = |b_opt: Option<&BTreeSet<String>>| -> bool {
        b_opt.is_some_and(|b| {
            b.contains("curated")
                || b.contains("inferred")
                || b.contains("pending_change")
                || b.contains("drifted")
                || b.contains("gate_failed")
        })
    };

    let mut util_modules = BTreeSet::new();
    let mut util_entities = BTreeSet::new();

    for mod_iri in modules {
        let Some(mod_ent) = entities.get(mod_iri) else {
            continue;
        };
        if has_important_badge(module_badges.get(mod_iri)) {
            continue;
        }
        let kids = module_children.get(mod_iri);
        let has_domain_or_role_kid = kids.is_some_and(|k_set| {
            k_set.iter().any(|k| {
                bindings_by_entity.contains_key(k)
                    || entities.get(k).is_some_and(|e| {
                        !e.roles.is_empty()
                            || e.entity_kind == "Endpoint"
                            || e.entity_kind == "DataStore"
                            || !e.contract_keys.is_empty()
                    })
            })
        });
        if has_domain_or_role_kid {
            continue;
        }

        let path_is_util = is_utility_repo_path(&mod_ent.repo_path);
        let fan_in = inbound_by_module
            .get(mod_iri.as_str())
            .map_or(0, HashSet::len);
        let fan_out = outbound_in_repo_by_module
            .get(mod_iri.as_str())
            .map_or(0, HashSet::len);

        if path_is_util || (fan_in >= 5 && fan_out == 0) {
            util_modules.insert(mod_iri.clone());
            if let Some(k_set) = kids {
                for k in k_set {
                    util_entities.insert(k.clone());
                }
            }
        }
    }

    for (ent_iri, ent) in entities {
        if ent.entity_kind == "Module" || util_entities.contains(ent_iri) {
            continue;
        }
        if bindings_by_entity.contains_key(ent_iri)
            || !ent.roles.is_empty()
            || ent.entity_kind == "Endpoint"
            || ent.entity_kind == "DataStore"
            || ent.entity_kind == "TypeDefinition"
            || !ent.contract_keys.is_empty()
            || has_important_badge(entity_badges.get(ent_iri))
        {
            continue;
        }
        let fan_in = inbound_by_entity
            .get(ent_iri.as_str())
            .map_or(0, HashSet::len);
        let fan_out = outbound_in_repo_by_entity
            .get(ent_iri.as_str())
            .map_or(0, HashSet::len);
        if is_utility_repo_path(&ent.repo_path) || (fan_in >= 5 && fan_out == 0) {
            util_entities.insert(ent_iri.clone());
        }
    }

    (util_modules, util_entities)
}

fn is_utility_repo_path(repo_path: &str) -> bool {
    const UTIL_TOKENS: &[&str] = &[
        "telemetry",
        "logging",
        "logger",
        "metrics",
        "tracing",
        "util",
        "utils",
        "helper",
        "helpers",
    ];
    for seg in repo_path.split('/') {
        let stem = seg.split('.').next().unwrap_or(seg).to_ascii_lowercase();
        if UTIL_TOKENS.contains(&stem.as_str()) {
            return true;
        }
    }
    false
}

fn build_hierarchy_slice(
    snap: &WorkspaceGraphSnapshot,
    level: C4Level,
    lens: HierarchyLens,
    params: &HierarchyQueryParams,
) -> HierarchyResponse {
    let parent_norm = params
        .parent
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let focus_norm = params
        .focus
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let mut unwrapped_root_id = None;
    let mut unwrapped_root_label = None;

    let (candidate_nodes, candidate_edges, filtered_utility_count, filtered_test_count, pinned_ids) =
        match level {
            C4Level::Level1 => {
                let (nodes, edges, filtered_u, filtered_t, pinned, unwrapped) = build_level1_slice(
                    snap,
                    lens,
                    parent_norm.as_deref(),
                    params.include_utilities,
                    params.include_tests,
                    params.auto_unwrap_single_root,
                );
                if let Some((rid, rlabel)) = unwrapped {
                    unwrapped_root_id = Some(rid);
                    unwrapped_root_label = Some(rlabel);
                }
                (nodes, edges, filtered_u, filtered_t, pinned)
            }
            C4Level::Level2 => build_level2_slice(
                snap,
                lens,
                parent_norm.as_deref(),
                params.include_utilities,
                params.include_tests,
                params.include_neighbors,
            ),
            C4Level::Level3 => build_level3_slice(
                snap,
                lens,
                parent_norm.as_deref(),
                focus_norm.as_deref(),
                params.include_utilities,
                params.include_tests,
            ),
        };

    let (nodes, edges, truncated, hidden_node_count, hidden_edge_count) =
        enforce_under_150_cap(candidate_nodes, candidate_edges, &pinned_ids);
    let total_visible_items = nodes.len() + edges.len();

    HierarchyResponse {
        level: level.as_u8(),
        lens: lens.as_str().to_string(),
        parent: parent_norm,
        focus: focus_norm,
        include_heuristic: params.include_heuristic,
        include_utilities: params.include_utilities,
        include_tests: params.include_tests,
        total_visible_items,
        truncated,
        hidden_node_count,
        hidden_edge_count,
        filtered_utility_count,
        filtered_test_count,
        behavioral_failed: snap.behavioral_failed,
        unwrapped_root_id,
        unwrapped_root_label,
        nodes,
        edges,
    }
}

pub(crate) fn is_excluded_test_entity(
    snap: &WorkspaceGraphSnapshot,
    ent_iri: &str,
    ent: &EntityRecord,
) -> bool {
    if !(ent.is_test_entity || grafr_semantic::enrich::is_test_or_fixture_path(&ent.repo_path)) {
        return false;
    }
    if snap
        .bindings_by_entity
        .get(ent_iri)
        .is_some_and(|b| !b.is_empty())
    {
        return false;
    }
    if let Some(ref mod_iri) = ent.enclosing_module
        && snap
            .bindings_by_entity
            .get(mod_iri)
            .is_some_and(|b| !b.is_empty())
    {
        return false;
    }
    true
}

fn is_excluded_test_module(snap: &WorkspaceGraphSnapshot, mod_iri: &str) -> bool {
    let Some(mod_ent) = snap.entities.get(mod_iri) else {
        return false;
    };
    if !(mod_ent.is_test_entity
        || grafr_semantic::enrich::is_test_or_fixture_path(&mod_ent.repo_path))
    {
        return false;
    }
    if snap
        .bindings_by_entity
        .get(mod_iri)
        .is_some_and(|b| !b.is_empty())
    {
        return false;
    }
    if snap.module_children.get(mod_iri).is_some_and(|kids| {
        kids.iter().any(|k| {
            snap.bindings_by_entity
                .get(k)
                .is_some_and(|b| !b.is_empty())
        })
    }) {
        return false;
    }
    true
}

fn entity_clusters_for_lens(
    snap: &WorkspaceGraphSnapshot,
    ent: &EntityRecord,
    lens: HierarchyLens,
) -> Vec<String> {
    match lens {
        HierarchyLens::Domain => {
            if let Some(b_list) = snap.bindings_by_entity.get(&ent.iri)
                && !b_list.is_empty()
            {
                return b_list.iter().map(|b| b.concept_iri.clone()).collect();
            }
            if let Some(ref mod_iri) = ent.enclosing_module
                && let Some(mod_b) = snap.bindings_by_entity.get(mod_iri)
                && !mod_b.is_empty()
            {
                return mod_b.iter().map(|b| b.concept_iri.clone()).collect();
            }
            let top_dir = top_level_group_for_path(&ent.repo_path);
            vec![format!("urn:grafr:cluster:unmapped:{top_dir}")]
        }
        HierarchyLens::Role => {
            if !ent.roles.is_empty() {
                return ent
                    .roles
                    .iter()
                    .map(|r| format!("urn:grafr:cluster:role:{r}"))
                    .collect();
            }
            let role_bucket = match ent.entity_kind.as_str() {
                "Endpoint" => "HttpHandler",
                "DataStore" => "DataStore",
                "TypeDefinition" => "DomainModel",
                _ => "CoreLogic",
            };
            vec![format!("urn:grafr:cluster:role:{role_bucket}")]
        }
        HierarchyLens::Contract => {
            if let Some(b_list) = snap.bindings_by_entity.get(&ent.iri)
                && !b_list.is_empty()
            {
                return b_list.iter().map(|b| b.concept_iri.clone()).collect();
            }
            let top_dir = top_level_group_for_path(&ent.repo_path);
            vec![format!("urn:grafr:cluster:boundary:{top_dir}")]
        }
    }
}

fn top_level_group_for_path(repo_path: &str) -> String {
    let norm = repo_path.trim_start_matches('/');
    match norm.split_once('/') {
        Some((top, _)) if !top.is_empty() => top.to_string(),
        _ => "root".to_string(),
    }
}

/// Splits snake_case, kebab-case, camelCase, PascalCase, and `::` identifiers into
/// human-readable title-cased words while preserving HTTP route keys as-is.
fn split_identifier_to_title(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.contains(' ') && !trimmed.contains("::") {
        return trimmed.to_string();
    }
    if trimmed.starts_with('/')
        || [
            "GET ", "POST ", "PUT ", "PATCH ", "DELETE ", "HEAD ", "OPTIONS ",
        ]
        .iter()
        .any(|p| trimmed.starts_with(p))
    {
        return trimmed.to_string();
    }

    let parts: Vec<String> = trimmed
        .split("::")
        .filter(|s| !s.is_empty())
        .map(humanize_segment)
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        trimmed.to_string()
    } else {
        parts.join(" · ")
    }
}

fn humanize_segment(segment: &str) -> String {
    let mut words: Vec<String> = Vec::new();
    for chunk in segment.split(['_', '-', '.']) {
        if chunk.is_empty() {
            continue;
        }
        let chars: Vec<char> = chunk.chars().collect();
        let mut current = String::new();
        for i in 0..chars.len() {
            let c = chars[i];
            if i > 0 && c.is_ascii_uppercase() {
                let prev = chars[i - 1];
                let next_is_lower = chars.get(i + 1).is_some_and(|n| n.is_ascii_lowercase());
                if (prev.is_ascii_lowercase()
                    || prev.is_ascii_digit()
                    || (prev.is_ascii_uppercase() && next_is_lower))
                    && !current.is_empty()
                {
                    words.push(std::mem::take(&mut current));
                }
            }
            current.push(c);
        }
        if !current.is_empty() {
            words.push(current);
        }
    }

    words
        .into_iter()
        .map(|w| {
            if w.len() >= 2
                && w.chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
            {
                w
            } else {
                let mut chars = w.chars();
                match chars.next() {
                    Some(first) => {
                        let mut s = first.to_uppercase().to_string();
                        s.push_str(&chars.as_str().to_lowercase());
                        s
                    }
                    None => String::new(),
                }
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) fn humanize_display_name(
    kind: &str,
    entity_kind: Option<&str>,
    label: &str,
    repo_path: Option<&str>,
) -> String {
    match kind {
        "domain_concept" | "unmapped_cluster" | "role_cluster" | "contract_boundary"
        | "external_package" | "external_symbol" => label.to_string(),
        "module" | "planned_module" => {
            let path = repo_path.unwrap_or(label);
            let norm = path.trim_start_matches('/').replace('\\', "/");
            let segments: Vec<&str> = norm.split('/').filter(|s| !s.is_empty()).collect();
            let Some(file_name) = segments.last().copied() else {
                return label.to_string();
            };
            let stem = file_name.split('.').next().unwrap_or(file_name);
            let lower_stem = stem.to_ascii_lowercase();
            let target = if matches!(lower_stem.as_str(), "mod" | "index" | "lib" | "__init__")
                && segments.len() >= 2
            {
                segments[segments.len() - 2]
            } else {
                stem
            };
            let humanized = split_identifier_to_title(target);
            if humanized.is_empty() {
                label.to_string()
            } else {
                humanized
            }
        }
        _ => {
            if entity_kind == Some("Module") {
                return humanize_display_name("module", entity_kind, label, repo_path);
            }
            let humanized = split_identifier_to_title(label);
            if humanized.is_empty() {
                label.to_string()
            } else {
                humanized
            }
        }
    }
}

pub(crate) fn resolve_concept_summary(
    snap: &WorkspaceGraphSnapshot,
    concept_iri: &str,
    module_count: usize,
    entity_count: usize,
) -> (Option<String>, Option<String>) {
    if let Some(concept) = snap.concepts.get(concept_iri)
        && let Some(ref def) = concept.definition
        && !def.trim().is_empty()
    {
        let src = if concept.curation_state.eq_ignore_ascii_case("curated") {
            "curated"
        } else {
            "inferred"
        };
        return (Some(def.trim().to_string()), Some(src.to_string()));
    }
    let comp_word = if module_count == 1 {
        "component"
    } else {
        "components"
    };
    let ent_word = if entity_count == 1 {
        "function/endpoint"
    } else {
        "functions/endpoints"
    };
    (
        Some(format!(
            "Business capability spanning {module_count} {comp_word} and {entity_count} {ent_word}."
        )),
        Some("synthesized".to_string()),
    )
}

pub(crate) fn resolve_entity_summary(
    snap: &WorkspaceGraphSnapshot,
    ent: &EntityRecord,
) -> (Option<String>, Option<String>) {
    if let Some(bindings) = snap.bindings_by_entity.get(&ent.iri) {
        if let Some(rat) = bindings.iter().find_map(|b| {
            b.curation_state
                .eq_ignore_ascii_case("curated")
                .then_some(b.rationale.as_deref())
                .flatten()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        }) {
            return (Some(rat.to_string()), Some("curated".to_string()));
        }
        if let Some(rat) = bindings.iter().find_map(|b| {
            b.rationale
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        }) {
            return (Some(rat.to_string()), Some("inferred".to_string()));
        }
    }

    if let Some(ref doc) = ent.doc_summary
        && !doc.trim().is_empty()
    {
        return (Some(doc.trim().to_string()), Some("docstring".to_string()));
    }

    let synth = match ent.entity_kind.as_str() {
        "Endpoint" => {
            if !ent.contract_keys.is_empty() {
                let keys: Vec<&str> = ent.contract_keys.iter().map(String::as_str).collect();
                format!(
                    "API endpoint handling {} in {}.",
                    keys.join(", "),
                    ent.repo_path
                )
            } else {
                format!("API endpoint defined in {}.", ent.repo_path)
            }
        }
        "DataStore" => format!(
            "Data store {} defined in {}.",
            ent.qualified_name, ent.repo_path
        ),
        "TypeDefinition" => format!("Data model defined in {}.", ent.repo_path),
        "Module" => {
            let (mut ep_c, mut fn_c, mut ty_c, mut ds_c) = (0usize, 0usize, 0usize, 0usize);
            if let Some(kids) = snap.module_children.get(&ent.iri) {
                for kid in kids {
                    if let Some(ke) = snap.entities.get(kid) {
                        match ke.entity_kind.as_str() {
                            "Endpoint" => ep_c += 1,
                            "Callable" => fn_c += 1,
                            "TypeDefinition" => ty_c += 1,
                            "DataStore" => ds_c += 1,
                            _ => {}
                        }
                    }
                }
            }
            let mut parts = Vec::new();
            if ep_c > 0 {
                parts.push(format!(
                    "{ep_c} {}",
                    if ep_c == 1 { "endpoint" } else { "endpoints" }
                ));
            }
            if fn_c > 0 {
                parts.push(format!(
                    "{fn_c} {}",
                    if fn_c == 1 { "function" } else { "functions" }
                ));
            }
            if ty_c > 0 {
                parts.push(format!(
                    "{ty_c} {}",
                    if ty_c == 1 { "type" } else { "types" }
                ));
            }
            if ds_c > 0 {
                parts.push(format!(
                    "{ds_c} {}",
                    if ds_c == 1 {
                        "data store"
                    } else {
                        "data stores"
                    }
                ));
            }
            if parts.is_empty() {
                format!("Component defined at {}.", ent.repo_path)
            } else {
                format!("Component containing {}.", parts.join(", "))
            }
        }
        _ => {
            let out_count = snap
                .outbound_edge_counts
                .get(&ent.iri)
                .copied()
                .unwrap_or(0);
            if out_count == 0 {
                format!("Function defined in {}.", ent.repo_path)
            } else {
                format!(
                    "Function in {} connecting to {out_count} outbound {}.",
                    ent.repo_path,
                    if out_count == 1 { "item" } else { "items" }
                )
            }
        }
    };

    (Some(synth), Some("synthesized".to_string()))
}

pub(crate) fn build_concept_children_map(
    concepts: &BTreeMap<String, ConceptRecord>,
) -> BTreeMap<String, BTreeSet<String>> {
    let mut children: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (c_iri, rec) in concepts {
        for broader in &rec.broader_iris {
            if broader != c_iri && concepts.contains_key(broader) {
                children
                    .entry(broader.clone())
                    .or_default()
                    .insert(c_iri.clone());
            }
        }
    }
    children
}

pub(crate) fn collect_concept_descendants_inclusive(
    root_iri: &str,
    children_map: &BTreeMap<String, BTreeSet<String>>,
) -> BTreeSet<String> {
    let mut visited = BTreeSet::new();
    let mut queue = VecDeque::new();
    visited.insert(root_iri.to_string());
    queue.push_back(root_iri.to_string());
    while let Some(curr) = queue.pop_front() {
        if let Some(kids) = children_map.get(&curr) {
            for kid in kids {
                if visited.insert(kid.clone()) {
                    queue.push_back(kid.clone());
                }
            }
        }
    }
    visited
}

fn find_root_concepts_cycle_safe(
    concepts: &BTreeMap<String, ConceptRecord>,
    children_map: &BTreeMap<String, BTreeSet<String>>,
) -> Vec<String> {
    let mut roots: Vec<String> = concepts
        .iter()
        .filter(|(c_iri, rec)| {
            !rec.broader_iris
                .iter()
                .any(|b| b != *c_iri && concepts.contains_key(b))
        })
        .map(|(c_iri, _)| c_iri.clone())
        .collect();

    let mut reachable = BTreeSet::new();
    for r in &roots {
        reachable.extend(collect_concept_descendants_inclusive(r, children_map));
    }

    // Ensure concepts participating solely in a pure SKOS cycle remain reachable at root Level 1.
    for c_iri in concepts.keys() {
        if !reachable.contains(c_iri) {
            roots.push(c_iri.clone());
            reachable.extend(collect_concept_descendants_inclusive(c_iri, children_map));
        }
    }

    roots.sort();
    roots.dedup();
    roots
}

pub(crate) fn build_entity_hierarchy_node(
    snap: &WorkspaceGraphSnapshot,
    ent: &EntityRecord,
    in_parent_scope: bool,
) -> HierarchyNode {
    let kind_slug = match ent.entity_kind.as_str() {
        "Endpoint" => "endpoint",
        "TypeDefinition" => "type_definition",
        "DataStore" => "data_store",
        "Callable" => "callable",
        "Module" => "module",
        _ => "code_entity",
    };

    if ent.entity_kind == "Module" {
        let kids = snap.module_children.get(&ent.iri);
        let mut roles = ent.roles.clone();
        let mut concepts = BTreeSet::new();
        let mut contracts = ent.contract_keys.clone();
        if let Some(bl) = snap.bindings_by_entity.get(&ent.iri) {
            for b in bl {
                concepts.insert(b.concept_iri.clone());
            }
        }
        if let Some(k_set) = kids {
            for k in k_set {
                if let Some(ke) = snap.entities.get(k) {
                    roles.extend(ke.roles.iter().cloned());
                    contracts.extend(ke.contract_keys.iter().cloned());
                }
                if let Some(bl) = snap.bindings_by_entity.get(k) {
                    for b in bl {
                        concepts.insert(b.concept_iri.clone());
                    }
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
        return HierarchyNode {
            id: ent.iri.clone(),
            kind: "module".to_string(),
            entity_kind: Some("Module".to_string()),
            label: ent.repo_path.clone(),
            display_name,
            summary,
            summary_source,
            has_child_concepts: false,
            broader_concepts: Vec::new(),
            start_line: ent.start_line,
            end_line: ent.end_line,
            drilldown_parent: Some(ent.iri.clone()),
            in_parent_scope,
            repo_path: Some(ent.repo_path.clone()),
            language: Some(ent.language.clone()),
            has_parse_error: ent.has_parse_error,
            visibility: Some(ent.visibility.clone()),
            signature: Some(ent.signature.clone()),
            interface_fingerprint: Some(ent.interface_fingerprint.clone()),
            curation_state: None,
            member_module_count: 1,
            member_entity_count: kids.map_or(0, BTreeSet::len),
            architectural_roles: roles.into_iter().collect(),
            domain_concepts: concepts.into_iter().collect(),
            contract_keys: contracts.into_iter().collect(),
            linked_test_count: snap.linked_test_count_for_entity(&ent.iri),
            badges: ordered_badges(snap.module_badges.get(&ent.iri)),
        };
    }

    let concepts: Vec<String> = snap
        .bindings_by_entity
        .get(&ent.iri)
        .map(|bl| {
            bl.iter()
                .map(|b| b.concept_iri.clone())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect()
        })
        .unwrap_or_default();
    let (summary, summary_source) = resolve_entity_summary(snap, ent);
    let display_name = humanize_display_name(
        kind_slug,
        Some(&ent.entity_kind),
        &ent.qualified_name,
        Some(&ent.repo_path),
    );

    HierarchyNode {
        id: ent.iri.clone(),
        kind: kind_slug.to_string(),
        entity_kind: Some(ent.entity_kind.clone()),
        label: ent.qualified_name.clone(),
        display_name,
        summary,
        summary_source,
        has_child_concepts: false,
        broader_concepts: Vec::new(),
        start_line: ent.start_line,
        end_line: ent.end_line,
        drilldown_parent: None,
        in_parent_scope,
        repo_path: Some(ent.repo_path.clone()),
        language: Some(ent.language.clone()),
        has_parse_error: ent.has_parse_error,
        visibility: Some(ent.visibility.clone()),
        signature: Some(ent.signature.clone()),
        interface_fingerprint: Some(ent.interface_fingerprint.clone()),
        curation_state: None,
        member_module_count: 0,
        member_entity_count: 0,
        architectural_roles: ent.roles.iter().cloned().collect(),
        domain_concepts: concepts,
        contract_keys: ent.contract_keys.iter().cloned().collect(),
        linked_test_count: snap.linked_test_count_for_entity(&ent.iri),
        badges: ordered_badges(snap.entity_badges.get(&ent.iri)),
    }
}

pub(crate) fn build_external_symbol_hierarchy_node(
    iri: &str,
    ext: &ExternalSymbolRecord,
) -> HierarchyNode {
    let label = match &ext.qualified_name {
        Some(sym) => format!("{}:{}#{sym}", ext.ecosystem, ext.package_name),
        None => format!("{}:{}", ext.ecosystem, ext.package_name),
    };
    HierarchyNode {
        id: iri.to_string(),
        kind: "external_symbol".to_string(),
        entity_kind: Some("ExternalSymbol".to_string()),
        display_name: label.clone(),
        label,
        summary: Some(format!(
            "External {} dependency from package {}.",
            ext.ecosystem, ext.package_name
        )),
        summary_source: Some("synthesized".to_string()),
        has_child_concepts: false,
        broader_concepts: Vec::new(),
        start_line: None,
        end_line: None,
        drilldown_parent: None,
        in_parent_scope: false,
        repo_path: None,
        language: Some(ext.ecosystem.clone()),
        has_parse_error: false,
        visibility: None,
        signature: None,
        interface_fingerprint: None,
        curation_state: None,
        member_module_count: 0,
        member_entity_count: 0,
        architectural_roles: Vec::new(),
        domain_concepts: Vec::new(),
        contract_keys: Vec::new(),
        linked_test_count: 0,
        badges: Vec::new(),
    }
}

#[allow(clippy::type_complexity)]
fn build_level1_slice(
    snap: &WorkspaceGraphSnapshot,
    lens: HierarchyLens,
    parent: Option<&str>,
    include_utilities: bool,
    include_tests: bool,
    auto_unwrap_single_root: bool,
) -> (
    Vec<HierarchyNode>,
    Vec<HierarchyEdge>,
    usize,
    usize,
    BTreeSet<String>,
    Option<(String, String)>,
) {
    #[derive(Default)]
    struct ClusterAcc {
        kind: String,
        label: String,
        curation_state: Option<String>,
        has_child_concepts: bool,
        broader_concepts: Vec<String>,
        modules: BTreeSet<String>,
        entities: BTreeSet<String>,
        roles: BTreeSet<String>,
        contract_keys: BTreeSet<String>,
        badges: BTreeSet<String>,
    }

    let mut clusters: BTreeMap<String, ClusterAcc> = BTreeMap::new();
    let mut filtered_utilities = 0usize;
    let mut filtered_tests = 0usize;
    let mut concept_to_visible: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut keep_unmapped = true;
    let mut unwrapped_root: Option<(String, String)> = None;

    // Under Domain lens, build recursive SKOS `skos:broader` hierarchy with cycle protection.
    if lens == HierarchyLens::Domain {
        let children_map = &snap.concept_children;
        let visible_concepts: Vec<String> = if let Some(raw_parent) = parent {
            let resolved_parent = if snap.concepts.contains_key(raw_parent) {
                Some(raw_parent.to_string())
            } else {
                let slug_iri = domain_concept_iri(raw_parent).as_str().to_string();
                snap.concepts.contains_key(&slug_iri).then_some(slug_iri)
            };
            keep_unmapped = false;
            match resolved_parent {
                Some(p_iri) => {
                    if let Some(direct_children) = children_map.get(&p_iri)
                        && !direct_children.is_empty()
                    {
                        direct_children.iter().cloned().collect()
                    } else {
                        vec![p_iri]
                    }
                }
                None => Vec::new(),
            }
        } else {
            let roots = find_root_concepts_cycle_safe(&snap.concepts, children_map);
            if auto_unwrap_single_root
                && roots.len() == 1
                && let Some(direct_children) = children_map.get(&roots[0])
                && !direct_children.is_empty()
            {
                let root_iri = roots[0].clone();
                let root_label = snap
                    .concepts
                    .get(&root_iri)
                    .map(|c| c.pref_label.clone())
                    .unwrap_or_else(|| root_iri.clone());
                unwrapped_root = Some((root_iri, root_label));
                direct_children.iter().cloned().collect()
            } else {
                roots
            }
        };

        for c_iri in visible_concepts {
            let Some(c) = snap.concepts.get(&c_iri) else {
                continue;
            };
            let subtree = snap.concept_descendants.get(&c_iri);
            let acc = clusters.entry(c_iri.clone()).or_default();
            acc.kind = "domain_concept".to_string();
            acc.label = c.pref_label.clone();
            acc.curation_state = Some(c.curation_state.clone());
            acc.has_child_concepts = children_map
                .get(&c_iri)
                .is_some_and(|kids| !kids.is_empty());
            acc.broader_concepts = c.broader_iris.clone();
            if let Some(sub_set) = subtree {
                for sub_iri in sub_set {
                    if let Some(b) = snap.concept_badges.get(sub_iri) {
                        acc.badges.extend(b.iter().cloned());
                    }
                    concept_to_visible
                        .entry(sub_iri.clone())
                        .or_default()
                        .insert(c_iri.clone());
                }
            }
        }
    }

    let contract_participating_entities: BTreeSet<String> = snap
        .contract_edges
        .iter()
        .flat_map(|e| [e.source_iri.clone(), e.target_iri.clone()])
        .collect();

    let mut entity_to_clusters: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for (ent_iri, ent) in &snap.entities {
        if !include_utilities
            && (snap.utility_entities.contains(ent_iri)
                || ent
                    .enclosing_module
                    .as_ref()
                    .is_some_and(|m| snap.utility_modules.contains(m)))
        {
            filtered_utilities += 1;
            continue;
        }

        // If a module has non-module children, let its children populate clusters so empty wrapper
        // modules don't double-count as unmapped when all their symbols are mapped!
        if ent.entity_kind == "Module"
            && snap
                .module_children
                .get(ent_iri)
                .is_some_and(|kids| !kids.is_empty())
        {
            continue;
        }

        if !include_tests && is_excluded_test_entity(snap, ent_iri, ent) {
            filtered_tests += 1;
            continue;
        }

        if lens == HierarchyLens::Contract
            && ent.contract_keys.is_empty()
            && !contract_participating_entities.contains(ent_iri)
        {
            continue;
        }

        let raw_assigned = entity_clusters_for_lens(snap, ent, lens);
        let assigned: Vec<String> = if lens == HierarchyLens::Domain {
            let mut rolled_up = BTreeSet::new();
            for cid in raw_assigned {
                if snap.concepts.contains_key(&cid) {
                    if let Some(visible_targets) = concept_to_visible.get(&cid) {
                        rolled_up.extend(visible_targets.iter().cloned());
                    }
                } else if keep_unmapped {
                    rolled_up.insert(cid);
                }
            }
            rolled_up.into_iter().collect()
        } else {
            raw_assigned
        };

        if assigned.is_empty() {
            continue;
        }
        entity_to_clusters.insert(ent_iri.clone(), assigned.clone());

        for cid in assigned {
            let acc = clusters.entry(cid.clone()).or_default();
            if acc.kind.is_empty() {
                if let Some(concept) = snap.concepts.get(&cid) {
                    acc.kind = "domain_concept".to_string();
                    acc.label = concept.pref_label.clone();
                    acc.curation_state = Some(concept.curation_state.clone());
                    acc.broader_concepts = concept.broader_iris.clone();
                    if let Some(cb) = snap.concept_badges.get(&cid) {
                        acc.badges.extend(cb.iter().cloned());
                    }
                } else if let Some(dir) = cid.strip_prefix("urn:grafr:cluster:unmapped:") {
                    acc.kind = "unmapped_cluster".to_string();
                    acc.label = format!("Unmapped ({dir})");
                } else if let Some(role) = cid.strip_prefix("urn:grafr:cluster:role:") {
                    acc.kind = "role_cluster".to_string();
                    acc.label = role.to_string();
                } else if let Some(boundary) = cid.strip_prefix("urn:grafr:cluster:boundary:") {
                    acc.kind = "contract_boundary".to_string();
                    acc.label = format!("Boundary ({boundary})");
                } else {
                    acc.kind = "cluster".to_string();
                    acc.label = cid.clone();
                }
            }

            acc.entities.insert(ent_iri.clone());
            if let Some(ref m) = ent.enclosing_module {
                acc.modules.insert(m.clone());
            }
            acc.roles.extend(ent.roles.iter().cloned());
            acc.contract_keys.extend(ent.contract_keys.iter().cloned());
            if let Some(eb) = snap.entity_badges.get(ent_iri) {
                acc.badges.extend(eb.iter().cloned());
            }
            if let Some(ref m) = ent.enclosing_module
                && let Some(mb) = snap.module_badges.get(m)
            {
                for b in mb {
                    if b == "gate_failed" || b == "pending_change" {
                        acc.badges.insert(b.clone());
                    }
                }
            }
        }
    }

    // Aggregate cross-cluster structural & ContractLink edges.
    let mut struct_agg: BTreeMap<(String, String), (usize, bool)> = BTreeMap::new();
    if lens != HierarchyLens::Contract {
        for rel in &snap.structural_edges {
            let Some(src_clusters) = entity_to_clusters.get(&rel.source_iri) else {
                continue;
            };
            let Some(dst_clusters) = entity_to_clusters.get(&rel.target_iri) else {
                continue;
            };
            let is_resolved = !rel.confidence.eq_ignore_ascii_case("heuristic");
            for sc in src_clusters {
                for dc in dst_clusters {
                    if sc != dc {
                        let entry = struct_agg.entry((sc.clone(), dc.clone())).or_default();
                        entry.0 += 1;
                        entry.1 |= is_resolved;
                    }
                }
            }
        }
    }

    let mut contract_agg: BTreeMap<(String, String), (usize, BTreeSet<String>)> = BTreeMap::new();
    for ce in &snap.contract_edges {
        let Some(src_clusters) = entity_to_clusters.get(&ce.source_iri) else {
            continue;
        };
        let Some(dst_clusters) = entity_to_clusters.get(&ce.target_iri) else {
            continue;
        };
        for sc in src_clusters {
            for dc in dst_clusters {
                if sc != dc {
                    let entry = contract_agg.entry((sc.clone(), dc.clone())).or_default();
                    entry.0 += 1;
                    entry.1.extend(ce.contract_keys.iter().cloned());
                }
            }
        }
    }

    let nodes: Vec<HierarchyNode> = clusters
        .into_iter()
        .map(|(cid, acc)| {
            let mod_count = acc.modules.len();
            let ent_count = acc.entities.len();
            let (summary, summary_source) = if acc.kind == "domain_concept" {
                resolve_concept_summary(snap, &cid, mod_count, ent_count)
            } else {
                let comp_word = if mod_count == 1 {
                    "component"
                } else {
                    "components"
                };
                let ent_word = if ent_count == 1 { "item" } else { "items" };
                let s = match acc.kind.as_str() {
                    "unmapped_cluster" => format!(
                        "Code area spanning {mod_count} {comp_word} and {ent_count} uncategorized {ent_word}."
                    ),
                    "role_cluster" => format!(
                        "Architectural layer containing {mod_count} {comp_word} and {ent_count} {ent_word}."
                    ),
                    "contract_boundary" => format!(
                        "Integration boundary spanning {mod_count} {comp_word} and {ent_count} {ent_word}."
                    ),
                    _ => format!("Group spanning {mod_count} {comp_word} and {ent_count} {ent_word}."),
                };
                (Some(s), Some("synthesized".to_string()))
            };
            let display_name = humanize_display_name(&acc.kind, None, &acc.label, None);
            let mut cluster_tests = BTreeSet::new();
            for ent_iri in &acc.entities {
                if let Some(tests) = snap.verifies_by_target.get(ent_iri) {
                    cluster_tests.extend(tests.iter().cloned());
                }
            }
            for mod_iri in &acc.modules {
                if let Some(tests) = snap.verifies_by_target.get(mod_iri) {
                    cluster_tests.extend(tests.iter().cloned());
                }
            }
            HierarchyNode {
                drilldown_parent: Some(cid.clone()),
                id: cid,
                kind: acc.kind,
                entity_kind: None,
                label: acc.label,
                display_name,
                summary,
                summary_source,
                has_child_concepts: acc.has_child_concepts,
                broader_concepts: acc.broader_concepts,
                start_line: None,
                end_line: None,
                in_parent_scope: true,
                repo_path: None,
                language: None,
                has_parse_error: false,
                visibility: None,
                signature: None,
                interface_fingerprint: None,
                curation_state: acc.curation_state,
                member_module_count: mod_count,
                member_entity_count: ent_count,
                architectural_roles: acc.roles.into_iter().collect(),
                domain_concepts: Vec::new(),
                contract_keys: acc.contract_keys.into_iter().collect(),
                linked_test_count: cluster_tests.len(),
                badges: ordered_badges(Some(&acc.badges)),
            }
        })
        .collect();

    let mut edges = Vec::new();
    for ((src, dst), (weight, any_resolved)) in struct_agg {
        let conf = if any_resolved {
            "resolved"
        } else {
            "heuristic"
        };
        edges.push(HierarchyEdge {
            id: format!("edge:depends_on:{src}->{dst}"),
            source: src,
            target: dst,
            kind: "depends_on".to_string(),
            confidence: conf.to_string(),
            weight,
            contract_keys: Vec::new(),
        });
    }
    for ((src, dst), (weight, keys)) in contract_agg {
        edges.push(HierarchyEdge {
            id: format!("edge:communicates_via:{src}->{dst}"),
            source: src,
            target: dst,
            kind: "communicates_via".to_string(),
            confidence: "resolved".to_string(),
            weight,
            contract_keys: keys.into_iter().collect(),
        });
    }

    (
        nodes,
        edges,
        filtered_utilities,
        filtered_tests,
        BTreeSet::new(),
        unwrapped_root,
    )
}

fn module_matches_parent_cluster(
    snap: &WorkspaceGraphSnapshot,
    mod_iri: &str,
    parent: &str,
    include_utilities: bool,
    include_tests: bool,
) -> bool {
    if mod_iri == parent {
        return true;
    }
    let mut check_entities = vec![mod_iri.to_string()];
    if let Some(kids) = snap.module_children.get(mod_iri) {
        check_entities.extend(kids.iter().cloned());
    }

    if parent.starts_with("urn:grafr:concept:") {
        let Some(target_concepts) = snap.concept_descendants.get(parent) else {
            return false;
        };
        return check_entities.iter().any(|e| {
            snap.bindings_by_entity
                .get(e)
                .is_some_and(|bl| bl.iter().any(|b| target_concepts.contains(&b.concept_iri)))
        });
    }

    if let Some(dir) = parent
        .strip_prefix("urn:grafr:cluster:unmapped:")
        .or_else(|| parent.strip_prefix("urn:grafr:cluster:boundary:"))
    {
        return snap.entities.get(mod_iri).is_some_and(|m| {
            if top_level_group_for_path(&m.repo_path) != dir {
                return false;
            }
            if !parent.starts_with("urn:grafr:cluster:unmapped:") {
                return true;
            }
            if snap.bindings_by_entity.contains_key(mod_iri) {
                return false;
            }
            match snap.module_children.get(mod_iri) {
                Some(kids) if !kids.is_empty() => kids.iter().any(|k| {
                    (include_utilities || !snap.utility_entities.contains(k))
                        && (include_tests
                            || snap
                                .entities
                                .get(k)
                                .is_none_or(|e| !is_excluded_test_entity(snap, k, e)))
                        && !snap.bindings_by_entity.contains_key(k)
                }),
                _ => true,
            }
        });
    }

    if let Some(role) = parent.strip_prefix("urn:grafr:cluster:role:") {
        return check_entities.iter().any(|e| {
            snap.entities.get(e).is_some_and(|ent| {
                entity_clusters_for_lens(snap, ent, HierarchyLens::Role)
                    .iter()
                    .any(|cid| cid.ends_with(&format!(":{role}")))
            })
        });
    }

    // Fallback: treat `parent` as a repository directory prefix or concept slug.
    let slug_concept = domain_concept_iri(parent).as_str().to_string();
    if snap.concepts.contains_key(&slug_concept) {
        return module_matches_parent_cluster(
            snap,
            mod_iri,
            &slug_concept,
            include_utilities,
            include_tests,
        );
    }
    let norm_prefix = normalize_repo_path(parent);
    snap.entities.get(mod_iri).is_some_and(|m| {
        m.repo_path == norm_prefix || m.repo_path.starts_with(&format!("{norm_prefix}/"))
    })
}

fn collect_planned_modules(
    snap: &WorkspaceGraphSnapshot,
) -> BTreeMap<String, Vec<&EvaluatedPlanOperation>> {
    let mut planned: BTreeMap<String, Vec<&EvaluatedPlanOperation>> = BTreeMap::new();
    for op in &snap.plan_status.operations {
        if op.kind == PlanOperationKind::RequireEntity
            && op.resolved_entity_iri.is_none()
            && let Some(ref rp) = op.repo_path
        {
            let m_iri = module_iri(rp).as_str().to_string();
            if !snap.modules.contains(&m_iri) {
                planned.entry(m_iri).or_default().push(op);
            }
        }
    }
    planned
}

fn planned_module_matches_parent(
    snap: &WorkspaceGraphSnapshot,
    mod_iri: &str,
    ops: &[&EvaluatedPlanOperation],
    parent: &str,
) -> bool {
    if mod_iri == parent {
        return true;
    }

    if parent.starts_with("urn:grafr:concept:") {
        let Some(target_concepts) = snap.concept_descendants.get(parent) else {
            return false;
        };
        return ops.iter().any(|op| {
            op.bound_concept
                .as_deref()
                .is_some_and(|c| target_concepts.contains(c))
        });
    }

    if let Some(dir) = parent
        .strip_prefix("urn:grafr:cluster:unmapped:")
        .or_else(|| parent.strip_prefix("urn:grafr:cluster:boundary:"))
    {
        return ops.iter().any(|op| {
            op.repo_path
                .as_deref()
                .is_some_and(|rp| top_level_group_for_path(rp) == dir)
                && (!parent.starts_with("urn:grafr:cluster:unmapped:")
                    || op.bound_concept.is_none())
        });
    }

    if let Some(role) = parent.strip_prefix("urn:grafr:cluster:role:") {
        return ops.iter().any(|op| {
            if op
                .required_roles
                .iter()
                .any(|r| r == role || r.strip_prefix(GR_NAMESPACE).unwrap_or(r) == role)
            {
                return true;
            }
            let bucket = match op.entity_kind.as_deref() {
                Some("Endpoint") => "HttpHandler",
                Some("DataStore") => "DataStore",
                Some("TypeDefinition") => "DomainModel",
                _ => "CoreLogic",
            };
            bucket == role
        });
    }

    let slug_concept = domain_concept_iri(parent).as_str().to_string();
    if snap.concepts.contains_key(&slug_concept) {
        return planned_module_matches_parent(snap, mod_iri, ops, &slug_concept);
    }
    let norm_prefix = normalize_repo_path(parent);
    ops.iter().any(|op| {
        op.repo_path
            .as_deref()
            .is_some_and(|rp| rp == norm_prefix || rp.starts_with(&format!("{norm_prefix}/")))
    })
}

fn require_entity_derived_iri(op: &EvaluatedPlanOperation) -> Option<String> {
    match (&op.repo_path, &op.qualified_name, op.entity_kind.as_deref()) {
        (Some(rp), Some(qn), _) => Some(code_entity_iri(rp, qn).as_str().to_string()),
        (Some(rp), None, Some(k)) if k.eq_ignore_ascii_case("Module") => {
            Some(module_iri(rp).as_str().to_string())
        }
        _ => None,
    }
}

fn find_require_entity_for_ref<'a>(
    snap: &'a WorkspaceGraphSnapshot,
    raw_ref: &str,
) -> Option<&'a EvaluatedPlanOperation> {
    snap.plan_status.operations.iter().find(|op| {
        op.kind == PlanOperationKind::RequireEntity
            && (op.operation_iri == raw_ref
                || op.target_entity.as_deref() == Some(raw_ref)
                || require_entity_derived_iri(op).as_deref() == Some(raw_ref))
    })
}

fn build_level2_slice(
    snap: &WorkspaceGraphSnapshot,
    lens: HierarchyLens,
    parent: Option<&str>,
    include_utilities: bool,
    include_tests: bool,
    include_neighbors: bool,
) -> (
    Vec<HierarchyNode>,
    Vec<HierarchyEdge>,
    usize,
    usize,
    BTreeSet<String>,
) {
    let mut filtered_utilities = 0usize;
    let mut filtered_tests = 0usize;
    let mut allowed_modules = BTreeSet::new();

    for mod_iri in &snap.modules {
        if !include_utilities
            && snap.utility_modules.contains(mod_iri)
            && parent != Some(mod_iri.as_str())
        {
            filtered_utilities += 1;
            continue;
        }
        if !include_tests
            && is_excluded_test_module(snap, mod_iri)
            && parent != Some(mod_iri.as_str())
        {
            filtered_tests += 1;
            continue;
        }
        allowed_modules.insert(mod_iri.clone());
    }

    let planned_modules = collect_planned_modules(snap);

    // Roll up entity-level structural & contract edges to `(module_or_ext_pkg, module_or_ext_pkg)`.
    let resolve_l2_endpoint = |iri: &str| -> Option<String> {
        if let Some(ent) = snap.entities.get(iri) {
            return ent.enclosing_module.clone();
        }
        if let Some(ext) = snap.external_symbols.get(iri) {
            return Some(ext.package_iri.clone());
        }
        if snap.external_packages.contains_key(iri) {
            return Some(iri.to_string());
        }
        None
    };

    let resolve_l2_plan_endpoint = |raw: &str| -> Option<String> {
        if let Some(ep) = resolve_l2_endpoint(raw) {
            return Some(ep);
        }
        if let Some(req_op) = find_require_entity_for_ref(snap, raw) {
            if let Some(ref concrete) = req_op.resolved_entity_iri
                && let Some(ep) = resolve_l2_endpoint(concrete)
            {
                return Some(ep);
            }
            if let Some(ref rp) = req_op.repo_path {
                return Some(module_iri(rp).as_str().to_string());
            }
        }
        if raw.starts_with("urn:grafr:entity:") {
            let mod_part = raw.split('#').next().unwrap_or(raw);
            if snap.modules.contains(mod_part) || planned_modules.contains_key(mod_part) {
                return Some(mod_part.to_string());
            }
        }
        if raw.starts_with("urn:grafr:ext:") {
            let pkg_part = raw.split('#').next().unwrap_or(raw);
            if snap.external_packages.contains_key(pkg_part) {
                return Some(pkg_part.to_string());
            }
        }
        None
    };

    let mut struct_agg: BTreeMap<(String, String), (usize, bool)> = BTreeMap::new();
    for rel in &snap.structural_edges {
        let (Some(src), Some(dst)) = (
            resolve_l2_endpoint(&rel.source_iri),
            resolve_l2_endpoint(&rel.target_iri),
        ) else {
            continue;
        };
        if src == dst {
            continue;
        }
        if (snap.modules.contains(&src) && !allowed_modules.contains(&src))
            || (snap.modules.contains(&dst) && !allowed_modules.contains(&dst))
        {
            continue;
        }
        let is_resolved = !rel.confidence.eq_ignore_ascii_case("heuristic");
        let entry = struct_agg.entry((src, dst)).or_default();
        entry.0 += 1;
        entry.1 |= is_resolved;
    }

    let mut contract_agg: BTreeMap<(String, String), (usize, BTreeSet<String>)> = BTreeMap::new();
    for ce in &snap.contract_edges {
        let (Some(src), Some(dst)) = (
            resolve_l2_endpoint(&ce.source_iri),
            resolve_l2_endpoint(&ce.target_iri),
        ) else {
            continue;
        };
        if src == dst {
            continue;
        }
        if (snap.modules.contains(&src) && !allowed_modules.contains(&src))
            || (snap.modules.contains(&dst) && !allowed_modules.contains(&dst))
        {
            continue;
        }
        let entry = contract_agg.entry((src, dst)).or_default();
        entry.0 += 1;
        entry.1.extend(ce.contract_keys.iter().cloned());
    }

    let mut planned_req_agg: BTreeMap<(String, String), usize> = BTreeMap::new();
    for op in &snap.plan_status.operations {
        if op.kind != PlanOperationKind::RequireRelation || op.satisfied {
            continue;
        }
        let raw_src = op
            .resolved_source_iri
            .as_deref()
            .or(op.relation_source.as_deref());
        let raw_dst = op
            .resolved_target_iri
            .as_deref()
            .or(op.relation_target.as_deref());
        let (Some(raw_src), Some(raw_dst)) = (raw_src, raw_dst) else {
            continue;
        };
        let (Some(src), Some(dst)) = (
            resolve_l2_plan_endpoint(raw_src),
            resolve_l2_plan_endpoint(raw_dst),
        ) else {
            continue;
        };
        if src == dst {
            continue;
        }
        if (snap.modules.contains(&src) && !allowed_modules.contains(&src))
            || (snap.modules.contains(&dst) && !allowed_modules.contains(&dst))
        {
            continue;
        }
        *planned_req_agg.entry((src, dst)).or_default() += 1;
    }

    let mut primary_scope: BTreeSet<String> = if let Some(p) = parent {
        allowed_modules
            .iter()
            .filter(|m| module_matches_parent_cluster(snap, m, p, include_utilities, include_tests))
            .cloned()
            .collect()
    } else {
        allowed_modules.clone()
    };

    if lens == HierarchyLens::Contract {
        let contract_mods: BTreeSet<String> = contract_agg
            .keys()
            .flat_map(|(s, d)| [s.clone(), d.clone()])
            .collect();
        primary_scope.retain(|m| {
            contract_mods.contains(m)
                || snap.module_children.get(m).is_some_and(|kids| {
                    kids.iter().any(|k| {
                        snap.entities
                            .get(k)
                            .is_some_and(|e| !e.contract_keys.is_empty())
                    })
                })
        });
    } else {
        for (mod_iri, ops) in &planned_modules {
            let matches = match parent {
                Some(p) => planned_module_matches_parent(snap, mod_iri, ops, p),
                None => true,
            };
            if matches {
                primary_scope.insert(mod_iri.clone());
            }
        }
    }

    let mut visible_ids = primary_scope.clone();
    if parent.is_some() {
        if include_neighbors {
            // Include direct 1-hop neighbor modules, planned modules, and external packages connected to `primary_scope`.
            for (src, dst) in struct_agg
                .keys()
                .chain(contract_agg.keys())
                .chain(planned_req_agg.keys())
            {
                if primary_scope.contains(src) {
                    visible_ids.insert(dst.clone());
                } else if primary_scope.contains(dst) {
                    visible_ids.insert(src.clone());
                }
            }
        }
    } else if lens != HierarchyLens::Contract && include_neighbors {
        // Include referenced external packages when showing top-level Level 2.
        for (src, dst) in struct_agg.keys() {
            if visible_ids.contains(src) && snap.external_packages.contains_key(dst) {
                visible_ids.insert(dst.clone());
            }
        }
        for pkg_iri in snap.external_packages.keys() {
            visible_ids.insert(pkg_iri.clone());
        }
    }

    let mut nodes = Vec::new();
    for id in &visible_ids {
        if let Some(mod_ent) = snap.entities.get(id) {
            nodes.push(build_entity_hierarchy_node(
                snap,
                mod_ent,
                primary_scope.contains(id),
            ));
        } else if let Some((eco, pkg, sym_count)) = snap.external_packages.get(id) {
            let label = format!("{eco}:{pkg}");
            nodes.push(HierarchyNode {
                id: id.clone(),
                kind: "external_package".to_string(),
                entity_kind: Some("ExternalSymbol".to_string()),
                display_name: label.clone(),
                label,
                summary: Some(format!(
                    "External {eco} package {pkg} ({sym_count} {}).",
                    if *sym_count == 1 {
                        "referenced symbol"
                    } else {
                        "referenced symbols"
                    }
                )),
                summary_source: Some("synthesized".to_string()),
                has_child_concepts: false,
                broader_concepts: Vec::new(),
                start_line: None,
                end_line: None,
                drilldown_parent: None,
                in_parent_scope: false,
                repo_path: None,
                language: Some(eco.clone()),
                has_parse_error: false,
                visibility: None,
                signature: None,
                interface_fingerprint: None,
                curation_state: None,
                member_module_count: 0,
                member_entity_count: *sym_count,
                architectural_roles: Vec::new(),
                domain_concepts: Vec::new(),
                contract_keys: Vec::new(),
                linked_test_count: 0,
                badges: Vec::new(),
            });
        } else if let Some(ops) = planned_modules.get(id) {
            let rp = ops
                .iter()
                .find_map(|o| o.repo_path.clone())
                .unwrap_or_else(|| id.trim_start_matches("urn:grafr:entity:").to_string());
            let mut roles = BTreeSet::new();
            let mut concepts = BTreeSet::new();
            let mut b = BTreeSet::from(["pending_change".to_string()]);
            for op in ops {
                for r in &op.required_roles {
                    roles.insert(r.strip_prefix(GR_NAMESPACE).unwrap_or(r).to_string());
                }
                if let Some(ref c) = op.bound_concept {
                    concepts.insert(c.clone());
                }
                if !op.satisfied || snap.behavioral_failed {
                    b.insert("gate_failed".to_string());
                }
            }
            let display_name =
                humanize_display_name("planned_module", Some("Module"), &rp, Some(&rp));
            let intent = ops.iter().find_map(|o| o.intent_prompt.clone());
            let (summary, summary_source) = match intent {
                Some(text) => (Some(text), Some("curated".to_string())),
                None => (
                    Some(format!(
                        "Planned component at {rp} with {} pending {}.",
                        ops.len(),
                        if ops.len() == 1 {
                            "requirement"
                        } else {
                            "requirements"
                        }
                    )),
                    Some("synthesized".to_string()),
                ),
            };
            nodes.push(HierarchyNode {
                id: id.clone(),
                kind: "planned_module".to_string(),
                entity_kind: Some("Module".to_string()),
                label: rp.clone(),
                display_name,
                summary,
                summary_source,
                has_child_concepts: false,
                broader_concepts: Vec::new(),
                start_line: None,
                end_line: None,
                drilldown_parent: Some(id.clone()),
                in_parent_scope: primary_scope.contains(id),
                repo_path: Some(rp),
                language: None,
                has_parse_error: false,
                visibility: None,
                signature: None,
                interface_fingerprint: None,
                curation_state: None,
                member_module_count: 1,
                member_entity_count: ops.len(),
                architectural_roles: roles.into_iter().collect(),
                domain_concepts: concepts.into_iter().collect(),
                contract_keys: Vec::new(),
                linked_test_count: 0,
                badges: ordered_badges(Some(&b)),
            });
        }
    }

    let mut edges = Vec::new();
    if lens != HierarchyLens::Contract {
        for ((src, dst), (weight, any_resolved)) in struct_agg {
            if visible_ids.contains(&src) && visible_ids.contains(&dst) {
                let conf = if any_resolved {
                    "resolved"
                } else {
                    "heuristic"
                };
                edges.push(HierarchyEdge {
                    id: format!("edge:depends_on:{src}->{dst}"),
                    source: src,
                    target: dst,
                    kind: "depends_on".to_string(),
                    confidence: conf.to_string(),
                    weight,
                    contract_keys: Vec::new(),
                });
            }
        }
    }
    for ((src, dst), (weight, keys)) in contract_agg {
        if visible_ids.contains(&src) && visible_ids.contains(&dst) {
            edges.push(HierarchyEdge {
                id: format!("edge:communicates_via:{src}->{dst}"),
                source: src,
                target: dst,
                kind: "communicates_via".to_string(),
                confidence: "resolved".to_string(),
                weight,
                contract_keys: keys.into_iter().collect(),
            });
        }
    }
    for ((src, dst), weight) in planned_req_agg {
        if visible_ids.contains(&src) && visible_ids.contains(&dst) {
            edges.push(HierarchyEdge {
                id: format!("edge:planned_require:{src}->{dst}"),
                source: src,
                target: dst,
                kind: "planned_require".to_string(),
                confidence: "planned".to_string(),
                weight,
                contract_keys: Vec::new(),
            });
        }
    }

    (
        nodes,
        edges,
        filtered_utilities,
        filtered_tests,
        primary_scope,
    )
}

fn resolve_module_param(snap: &WorkspaceGraphSnapshot, raw_parent: &str) -> Option<String> {
    if snap.modules.contains(raw_parent) {
        return Some(raw_parent.to_string());
    }
    let m_iri = module_iri(raw_parent).as_str().to_string();
    if snap.modules.contains(&m_iri) {
        return Some(m_iri);
    }
    if let Some((mod_part, _)) = raw_parent.split_once('#')
        && snap.modules.contains(mod_part)
    {
        return Some(mod_part.to_string());
    }
    let planned_modules = collect_planned_modules(snap);
    if planned_modules.contains_key(raw_parent) {
        return Some(raw_parent.to_string());
    }
    if planned_modules.contains_key(&m_iri) {
        return Some(m_iri);
    }
    if let Some((mod_part, _)) = raw_parent.split_once('#')
        && planned_modules.contains_key(mod_part)
    {
        return Some(mod_part.to_string());
    }
    None
}

fn resolve_entity_param(snap: &WorkspaceGraphSnapshot, raw: &str) -> Option<String> {
    if snap.entities.contains_key(raw) || snap.external_symbols.contains_key(raw) {
        return Some(raw.to_string());
    }
    if let Some((path, sym)) = raw.split_once('#') {
        let cand = code_entity_iri(path, sym).as_str().to_string();
        if snap.entities.contains_key(&cand) {
            return Some(cand);
        }
    }
    None
}

fn build_level3_slice(
    snap: &WorkspaceGraphSnapshot,
    lens: HierarchyLens,
    parent: Option<&str>,
    focus: Option<&str>,
    include_utilities: bool,
    include_tests: bool,
) -> (
    Vec<HierarchyNode>,
    Vec<HierarchyEdge>,
    usize,
    usize,
    BTreeSet<String>,
) {
    let mut filtered_utilities = 0usize;
    let mut filtered_tests = 0usize;
    let resolved_mod = parent.and_then(|p| resolve_module_param(snap, p));
    let resolved_focus = focus.and_then(|f| resolve_entity_param(snap, f));

    let mut seeds = BTreeSet::new();
    let mut pinned = BTreeSet::new();

    let mut unrealized_req_entities: BTreeMap<String, &EvaluatedPlanOperation> = BTreeMap::new();
    let mut req_entity_aliases: BTreeMap<String, String> = BTreeMap::new();
    for op in &snap.plan_status.operations {
        if op.kind == PlanOperationKind::RequireEntity && op.resolved_entity_iri.is_none() {
            unrealized_req_entities.insert(op.operation_iri.clone(), op);
            if let Some(ref te) = op.target_entity {
                req_entity_aliases.insert(te.clone(), op.operation_iri.clone());
            }
            if let Some(derived) = require_entity_derived_iri(op) {
                req_entity_aliases.insert(derived, op.operation_iri.clone());
            }
        }
    }

    let resolve_l3_node_candidate = |raw: &str| -> Option<String> {
        if let Some(ent) = snap.entities.get(raw) {
            if ent.entity_kind == "Module" {
                return None;
            }
            return Some(raw.to_string());
        }
        if snap.external_symbols.contains_key(raw) {
            return Some(raw.to_string());
        }
        if unrealized_req_entities.contains_key(raw) {
            return Some(raw.to_string());
        }
        if let Some(mapped_op) = req_entity_aliases.get(raw) {
            return Some(mapped_op.clone());
        }
        None
    };

    if let Some(ref f_iri) = resolved_focus {
        seeds.insert(f_iri.clone());
        pinned.insert(f_iri.clone());
    } else if let Some(raw_focus) = focus
        && let Some(planned_focus) = resolve_l3_node_candidate(raw_focus)
    {
        seeds.insert(planned_focus.clone());
        pinned.insert(planned_focus);
    }

    if let Some(ref mod_iri) = resolved_mod {
        let mod_is_test = snap.entities.get(mod_iri).is_some_and(|m| {
            m.is_test_entity || grafr_semantic::enrich::is_test_or_fixture_path(&m.repo_path)
        });
        if let Some(kids) = snap.module_children.get(mod_iri) {
            for k in kids {
                if !include_utilities && snap.utility_entities.contains(k) {
                    filtered_utilities += 1;
                    continue;
                }
                if !include_tests
                    && !mod_is_test
                    && snap
                        .entities
                        .get(k)
                        .is_some_and(|e| is_excluded_test_entity(snap, k, e))
                {
                    filtered_tests += 1;
                    continue;
                }
                seeds.insert(k.clone());
            }
        }
        for op in unrealized_req_entities.values() {
            if op
                .repo_path
                .as_deref()
                .is_some_and(|rp| &module_iri(rp).as_str().to_string() == mod_iri)
            {
                seeds.insert(op.operation_iri.clone());
            }
        }
        if seeds.is_empty() && snap.entities.contains_key(mod_iri) {
            seeds.insert(mod_iri.clone());
        }
    } else if seeds.is_empty() {
        for (ent_iri, ent) in &snap.entities {
            if ent.entity_kind == "Module" {
                continue;
            }
            if !include_utilities && snap.utility_entities.contains(ent_iri) {
                filtered_utilities += 1;
                continue;
            }
            if !include_tests && is_excluded_test_entity(snap, ent_iri, ent) {
                filtered_tests += 1;
                continue;
            }
            if lens == HierarchyLens::Contract && ent.contract_keys.is_empty() {
                continue;
            }
            seeds.insert(ent_iri.clone());
        }
        for op_iri in unrealized_req_entities.keys() {
            seeds.insert(op_iri.clone());
        }
    }

    // Traverse precomputed adjacency lists across non-module entities & external symbols
    // (plus a small local map for any unrealized `RequireRelation` edges) for 1–2 hop expansion.
    let mut planned_adj: HashMap<String, Vec<String>> = HashMap::new();
    let mut planned_req_edges: Vec<(String, String)> = Vec::new();
    for op in &snap.plan_status.operations {
        if op.kind != PlanOperationKind::RequireRelation || op.satisfied {
            continue;
        }
        let raw_src = op
            .resolved_source_iri
            .as_deref()
            .or(op.relation_source.as_deref());
        let raw_dst = op
            .resolved_target_iri
            .as_deref()
            .or(op.relation_target.as_deref());
        let (Some(raw_src), Some(raw_dst)) = (raw_src, raw_dst) else {
            continue;
        };
        let (Some(src), Some(dst)) = (
            resolve_l3_node_candidate(raw_src),
            resolve_l3_node_candidate(raw_dst),
        ) else {
            continue;
        };
        if src == dst {
            continue;
        }
        planned_adj
            .entry(src.clone())
            .or_default()
            .push(dst.clone());
        planned_adj
            .entry(dst.clone())
            .or_default()
            .push(src.clone());
        planned_req_edges.push((src, dst));
    }

    let is_hidden_test = |iri: &str| -> bool {
        !include_tests
            && !seeds.contains(iri)
            && snap
                .entities
                .get(iri)
                .is_some_and(|e| is_excluded_test_entity(snap, iri, e))
    };

    let can_traverse_struct = |src: &str, dst: &str| -> bool {
        !snap.modules.contains(src)
            && !snap.modules.contains(dst)
            && (include_utilities
                || (!snap.utility_entities.contains(src) && !snap.utility_entities.contains(dst)))
            && !is_hidden_test(src)
            && !is_hidden_test(dst)
    };

    let can_traverse_contract =
        |src: &str, dst: &str| -> bool { !is_hidden_test(src) && !is_hidden_test(dst) };

    let max_hops = if resolved_focus.is_some()
        || focus.is_some_and(|f| !f.trim().is_empty() && !seeds.is_empty())
    {
        2usize
    } else if resolved_mod.is_some() {
        1usize
    } else {
        0usize
    };

    let mut visited = seeds.clone();
    if max_hops > 0 {
        let mut queue: VecDeque<(String, usize)> =
            seeds.iter().map(|s| (s.clone(), 0usize)).collect();
        while let Some((curr, depth)) = queue.pop_front() {
            if depth >= max_hops {
                continue;
            }
            if let Some(idxs) = snap.outbound_struct_adj.get(&curr) {
                for &i in idxs {
                    let rel = &snap.structural_edges[i];
                    if can_traverse_struct(&rel.source_iri, &rel.target_iri)
                        && visited.insert(rel.target_iri.clone())
                    {
                        queue.push_back((rel.target_iri.clone(), depth + 1));
                    }
                }
            }
            if let Some(idxs) = snap.inbound_struct_adj.get(&curr) {
                for &i in idxs {
                    let rel = &snap.structural_edges[i];
                    if can_traverse_struct(&rel.source_iri, &rel.target_iri)
                        && visited.insert(rel.source_iri.clone())
                    {
                        queue.push_back((rel.source_iri.clone(), depth + 1));
                    }
                }
            }
            if let Some(idxs) = snap.outbound_contract_adj.get(&curr) {
                for &i in idxs {
                    let ce = &snap.contract_edges[i];
                    if can_traverse_contract(&ce.source_iri, &ce.target_iri)
                        && visited.insert(ce.target_iri.clone())
                    {
                        queue.push_back((ce.target_iri.clone(), depth + 1));
                    }
                }
            }
            if let Some(idxs) = snap.inbound_contract_adj.get(&curr) {
                for &i in idxs {
                    let ce = &snap.contract_edges[i];
                    if can_traverse_contract(&ce.source_iri, &ce.target_iri)
                        && visited.insert(ce.source_iri.clone())
                    {
                        queue.push_back((ce.source_iri.clone(), depth + 1));
                    }
                }
            }
            if let Some(neighbors) = planned_adj.get(&curr) {
                for next in neighbors {
                    if visited.insert(next.clone()) {
                        queue.push_back((next.clone(), depth + 1));
                    }
                }
            }
        }
    }

    let mut nodes = Vec::new();
    for id in &visited {
        if let Some(ent) = snap.entities.get(id) {
            nodes.push(build_entity_hierarchy_node(snap, ent, seeds.contains(id)));
        } else if let Some(ext) = snap.external_symbols.get(id) {
            nodes.push(build_external_symbol_hierarchy_node(id, ext));
        } else if let Some(op) = unrealized_req_entities.get(id) {
            let mut b = BTreeSet::from(["pending_change".to_string()]);
            if !op.satisfied || snap.behavioral_failed {
                b.insert("gate_failed".to_string());
            }
            let label = op
                .qualified_name
                .clone()
                .or_else(|| op.intent_prompt.clone())
                .unwrap_or_else(|| op.operation_iri.clone());
            let display_name = humanize_display_name(
                "planned_entity",
                op.entity_kind.as_deref(),
                &label,
                op.repo_path.as_deref(),
            );
            let (summary, summary_source) = match op.intent_prompt.as_deref().map(str::trim) {
                Some(text) if !text.is_empty() => {
                    (Some(text.to_string()), Some("curated".to_string()))
                }
                _ => (
                    Some(format!(
                        "Planned {} required by active change plan.",
                        op.entity_kind.as_deref().unwrap_or("item").to_lowercase()
                    )),
                    Some("synthesized".to_string()),
                ),
            };
            nodes.push(HierarchyNode {
                id: op.operation_iri.clone(),
                kind: "planned_entity".to_string(),
                entity_kind: op.entity_kind.clone(),
                label,
                display_name,
                summary,
                summary_source,
                has_child_concepts: false,
                broader_concepts: Vec::new(),
                start_line: None,
                end_line: None,
                drilldown_parent: None,
                in_parent_scope: seeds.contains(id),
                repo_path: op.repo_path.clone(),
                language: None,
                has_parse_error: false,
                visibility: None,
                signature: None,
                interface_fingerprint: None,
                curation_state: None,
                member_module_count: 0,
                member_entity_count: 0,
                architectural_roles: op
                    .required_roles
                    .iter()
                    .map(|r| r.strip_prefix(GR_NAMESPACE).unwrap_or(r).to_string())
                    .collect(),
                domain_concepts: op.bound_concept.iter().cloned().collect(),
                contract_keys: Vec::new(),
                linked_test_count: 0,
                badges: ordered_badges(Some(&b)),
            });
        }
    }

    let visible_node_ids: BTreeSet<String> = nodes.iter().map(|n| n.id.clone()).collect();
    let mut edges = Vec::new();

    if lens != HierarchyLens::Contract {
        for src in &visible_node_ids {
            if let Some(idxs) = snap.outbound_struct_adj.get(src) {
                for &i in idxs {
                    let rel = &snap.structural_edges[i];
                    if visible_node_ids.contains(&rel.target_iri) {
                        let norm_kind = if rel.kind == "calls" {
                            "calls"
                        } else {
                            "depends_on"
                        };
                        edges.push(HierarchyEdge {
                            id: format!(
                                "edge:{norm_kind}:{}:{}->{}",
                                rel.confidence, rel.source_iri, rel.target_iri
                            ),
                            source: rel.source_iri.clone(),
                            target: rel.target_iri.clone(),
                            kind: norm_kind.to_string(),
                            confidence: rel.confidence.clone(),
                            weight: 1,
                            contract_keys: Vec::new(),
                        });
                    }
                }
            }
        }
    }

    for src in &visible_node_ids {
        if let Some(idxs) = snap.outbound_contract_adj.get(src) {
            for &i in idxs {
                let ce = &snap.contract_edges[i];
                if visible_node_ids.contains(&ce.target_iri) {
                    edges.push(HierarchyEdge {
                        id: format!("edge:communicates_via:{}->{}", ce.source_iri, ce.target_iri),
                        source: ce.source_iri.clone(),
                        target: ce.target_iri.clone(),
                        kind: "communicates_via".to_string(),
                        confidence: "resolved".to_string(),
                        weight: 1,
                        contract_keys: ce.contract_keys.clone(),
                    });
                }
            }
        }
    }

    for (src, dst) in planned_req_edges {
        if visible_node_ids.contains(&src) && visible_node_ids.contains(&dst) {
            edges.push(HierarchyEdge {
                id: format!("edge:planned_require:{src}->{dst}"),
                source: src,
                target: dst,
                kind: "planned_require".to_string(),
                confidence: "planned".to_string(),
                weight: 1,
                contract_keys: Vec::new(),
            });
        }
    }

    if pinned.is_empty() {
        pinned = seeds;
    }
    (nodes, edges, filtered_utilities, filtered_tests, pinned)
}

fn enforce_under_150_cap(
    mut candidate_nodes: Vec<HierarchyNode>,
    mut candidate_edges: Vec<HierarchyEdge>,
    pinned_ids: &BTreeSet<String>,
) -> (Vec<HierarchyNode>, Vec<HierarchyEdge>, bool, usize, usize) {
    // Deduplicate deterministically first.
    candidate_nodes.sort_by(|a, b| a.id.cmp(&b.id));
    candidate_nodes.dedup_by(|a, b| a.id == b.id);
    candidate_edges.sort_by(|a, b| a.id.cmp(&b.id));
    candidate_edges.dedup_by(|a, b| a.id == b.id);

    let total_nodes = candidate_nodes.len();
    let total_edges = candidate_edges.len();

    if total_nodes + total_edges <= MAX_VISIBLE_ITEMS {
        return (candidate_nodes, candidate_edges, false, 0, 0);
    }

    // Compute incident degree per candidate node for deterministic architectural importance ranking.
    let mut degree: BTreeMap<String, usize> = BTreeMap::new();
    for e in &candidate_edges {
        *degree.entry(e.source.clone()).or_default() += e.weight.max(1);
        *degree.entry(e.target.clone()).or_default() += e.weight.max(1);
    }

    let node_tier = |n: &HierarchyNode| -> u8 {
        let mut score = 0u8;
        if pinned_ids.contains(&n.id) || n.in_parent_scope {
            score += 4;
        }
        if n.badges
            .iter()
            .any(|b| b == "gate_failed" || b == "pending_change" || b == "drifted")
        {
            score += 8;
        }
        score += match n.kind.as_str() {
            "domain_concept" | "endpoint" | "data_store" | "type_definition" | "planned_entity"
            | "planned_module" => 3,
            "module" | "role_cluster" | "contract_boundary" => 2,
            "callable" | "unmapped_cluster" => 1,
            _ => 0,
        };
        score
    };

    candidate_nodes.sort_by(|a, b| {
        node_tier(b)
            .cmp(&node_tier(a))
            .then_with(|| {
                degree
                    .get(&b.id)
                    .unwrap_or(&0)
                    .cmp(degree.get(&a.id).unwrap_or(&0))
            })
            .then_with(|| b.member_entity_count.cmp(&a.member_entity_count))
            .then_with(|| a.id.cmp(&b.id))
    });

    let node_cap = MAX_VISIBLE_NODES_WHEN_TRUNCATED.min(candidate_nodes.len());
    let mut kept_nodes: Vec<HierarchyNode> = candidate_nodes.into_iter().take(node_cap).collect();
    kept_nodes.sort_by(|a, b| a.id.cmp(&b.id));
    let kept_ids: BTreeSet<String> = kept_nodes.iter().map(|n| n.id.clone()).collect();

    let mut incident_edges: Vec<HierarchyEdge> = candidate_edges
        .into_iter()
        .filter(|e| kept_ids.contains(&e.source) && kept_ids.contains(&e.target))
        .collect();

    let edge_tier = |e: &HierarchyEdge| -> u8 {
        match e.kind.as_str() {
            "communicates_via" | "planned_require" | "planned_forbid" => 3,
            _ if e.confidence == "resolved" => 2,
            _ => 1,
        }
    };

    incident_edges.sort_by(|a, b| {
        edge_tier(b)
            .cmp(&edge_tier(a))
            .then_with(|| b.weight.cmp(&a.weight))
            .then_with(|| a.source.cmp(&b.source))
            .then_with(|| a.target.cmp(&b.target))
            .then_with(|| a.id.cmp(&b.id))
    });

    let max_edges = MAX_VISIBLE_ITEMS.saturating_sub(kept_nodes.len());
    let mut kept_edges: Vec<HierarchyEdge> = incident_edges.into_iter().take(max_edges).collect();
    kept_edges.sort_by(|a, b| a.id.cmp(&b.id));

    let hidden_nodes = total_nodes.saturating_sub(kept_nodes.len());
    let hidden_edges = total_edges.saturating_sub(kept_edges.len());

    (kept_nodes, kept_edges, true, hidden_nodes, hidden_edges)
}

fn parse_vocab_concepts(vocab_triples: &[Triple]) -> BTreeMap<String, ConceptRecord> {
    let skos_concept = format!("{SKOS_NAMESPACE}Concept");
    let p_pref = format!("{SKOS_NAMESPACE}prefLabel");
    let p_alt = format!("{SKOS_NAMESPACE}altLabel");
    let p_def = format!("{SKOS_NAMESPACE}definition");
    let p_broader = format!("{SKOS_NAMESPACE}broader");
    let p_curation = format!("{GR_NAMESPACE}curationState");

    #[derive(Default)]
    struct Raw {
        is_concept: bool,
        pref: Option<String>,
        alt_labels: BTreeSet<String>,
        definition: Option<String>,
        broader: BTreeSet<String>,
        curation: Option<String>,
    }

    let mut map: BTreeMap<String, Raw> = BTreeMap::new();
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
                map.entry(iri).or_default().is_concept = true;
            }
        } else if p == p_pref {
            if let Term::Literal(ref lit) = t.object {
                let r = map.entry(iri).or_default();
                r.is_concept = true;
                r.pref = Some(lit.value().to_string());
            }
        } else if p == p_alt {
            if let Term::Literal(ref lit) = t.object {
                let text = lit.value().trim();
                if !text.is_empty() {
                    map.entry(iri)
                        .or_default()
                        .alt_labels
                        .insert(text.to_string());
                }
            }
        } else if p == p_def {
            if let Term::Literal(ref lit) = t.object {
                let text = lit.value().trim();
                if !text.is_empty() {
                    map.entry(iri).or_default().definition = Some(text.to_string());
                }
            }
        } else if p == p_broader {
            if let Term::NamedNode(ref o) = t.object {
                map.entry(iri)
                    .or_default()
                    .broader
                    .insert(o.as_str().to_string());
            }
        } else if p == p_curation
            && let Term::Literal(ref lit) = t.object
        {
            map.entry(iri).or_default().curation = Some(lit.value().to_string());
        }
    }

    let mut out = BTreeMap::new();
    for (iri, r) in map {
        if !r.is_concept {
            continue;
        }
        let fallback = iri.rsplit(':').next().unwrap_or(&iri).to_string();
        out.insert(
            iri,
            ConceptRecord {
                pref_label: r.pref.unwrap_or(fallback),
                alt_labels: r.alt_labels.into_iter().collect(),
                definition: r.definition,
                broader_iris: r.broader.into_iter().collect(),
                curation_state: r.curation.unwrap_or_else(|| "inferred".to_string()),
            },
        );
    }
    out
}

fn parse_semantic_bindings(semantic_triples: &[Triple]) -> Vec<BindingRecord> {
    let cls_binding = format!("{GR_NAMESPACE}SemanticBinding");
    let p_subj = format!("{GR_NAMESPACE}subjectEntity");
    let p_bound = format!("{GR_NAMESPACE}boundConcept");
    let p_curation = format!("{GR_NAMESPACE}curationState");
    let p_drift = format!("{GR_NAMESPACE}driftState");
    let p_fp = format!("{GR_NAMESPACE}interfaceFingerprint");
    let p_attr = format!("{PROV_NAMESPACE}wasAttributedTo");
    let p_comment = format!("{RDFS_NAMESPACE}comment");

    #[derive(Default)]
    struct Raw {
        is_binding: bool,
        subj: Option<String>,
        concept: Option<String>,
        curation: Option<String>,
        drift: Option<String>,
        interface_fingerprint: Option<String>,
        attributed_to: Option<String>,
        rationale: Option<String>,
    }

    let mut map: BTreeMap<String, Raw> = BTreeMap::new();
    for t in semantic_triples {
        let NamedOrBlankNode::NamedNode(ref s) = t.subject else {
            continue;
        };
        let iri = s.as_str().to_string();
        let p = t.predicate.as_str();
        if p == RDF_TYPE_IRI {
            if let Term::NamedNode(ref o) = t.object
                && o.as_str() == cls_binding
            {
                map.entry(iri).or_default().is_binding = true;
            }
        } else if p == p_subj {
            if let Term::NamedNode(ref o) = t.object {
                map.entry(iri).or_default().subj = Some(o.as_str().to_string());
            }
        } else if p == p_bound {
            if let Term::NamedNode(ref o) = t.object {
                map.entry(iri).or_default().concept = Some(o.as_str().to_string());
            }
        } else if p == p_curation {
            if let Term::Literal(ref lit) = t.object {
                map.entry(iri).or_default().curation = Some(lit.value().to_string());
            }
        } else if p == p_drift {
            if let Term::Literal(ref lit) = t.object {
                map.entry(iri).or_default().drift = Some(lit.value().to_string());
            }
        } else if p == p_fp {
            if let Term::Literal(ref lit) = t.object {
                map.entry(iri).or_default().interface_fingerprint = Some(lit.value().to_string());
            }
        } else if p == p_attr {
            if let Term::NamedNode(ref o) = t.object {
                map.entry(iri).or_default().attributed_to = Some(o.as_str().to_string());
            }
        } else if p == p_comment
            && let Term::Literal(ref lit) = t.object
        {
            let text = lit.value().trim();
            if !text.is_empty() {
                map.entry(iri).or_default().rationale = Some(text.to_string());
            }
        }
    }

    let mut out = Vec::new();
    for (b_iri, r) in map {
        if !r.is_binding {
            continue;
        }
        let (Some(subj), Some(concept)) = (r.subj, r.concept) else {
            continue;
        };
        out.push(BindingRecord {
            binding_iri: b_iri,
            subject_entity: subj,
            concept_iri: concept,
            curation_state: r.curation.unwrap_or_else(|| "inferred".to_string()),
            drift_state: r.drift.unwrap_or_else(|| "verified".to_string()),
            interface_fingerprint: r.interface_fingerprint.unwrap_or_default(),
            attributed_to: r.attributed_to,
            rationale: r.rationale,
        });
    }
    out
}

type ParsedActualGraph = (
    BTreeMap<String, EntityRecord>,
    BTreeSet<String>,
    BTreeMap<String, BTreeSet<String>>,
    BTreeMap<String, ExternalSymbolRecord>,
    BTreeMap<String, (String, String, usize)>,
    Vec<StructuralEdgeRecord>,
    Vec<ContractEdgeRecord>,
    BTreeMap<String, BTreeSet<String>>,
);

fn parse_actual_graph(actual_triples: &[Triple], include_heuristic: bool) -> ParsedActualGraph {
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
    let p_fp = format!("{GR_NAMESPACE}interfaceFingerprint");
    let p_doc_summary = format!("{GR_NAMESPACE}docSummary");
    let p_start_line = format!("{GR_NAMESPACE}startLine");
    let p_end_line = format!("{GR_NAMESPACE}endLine");
    let p_parse_err = format!("{GR_NAMESPACE}hasParseError");
    let p_is_test = format!("{GR_NAMESPACE}isTestEntity");
    let p_role = format!("{GR_NAMESPACE}hasRole");
    let p_contract = format!("{GR_NAMESPACE}contractKey");
    let p_eco = format!("{GR_NAMESPACE}ecosystem");
    let p_pkg = format!("{GR_NAMESPACE}packageName");
    let p_rel_src = format!("{GR_NAMESPACE}relationSource");
    let p_rel_dst = format!("{GR_NAMESPACE}relationTarget");
    let p_rel_kind = format!("{GR_NAMESPACE}relationKind");
    let p_res_conf = format!("{GR_NAMESPACE}resolutionConfidence");
    let p_comm_via = format!("{GR_NAMESPACE}communicatesVia");
    let p_verifies = format!("{GR_NAMESPACE}verifies");

    let mut reified_iris = HashSet::new();
    let mut ext_iris = HashSet::new();
    for t in actual_triples {
        if t.predicate.as_str() == RDF_TYPE_IRI
            && let (NamedOrBlankNode::NamedNode(s), Term::NamedNode(o)) = (&t.subject, &t.object)
        {
            if o.as_str() == cls_struct_rel {
                reified_iris.insert(s.as_str().to_string());
            } else if o.as_str() == cls_ext_sym {
                ext_iris.insert(s.as_str().to_string());
            }
        }
    }

    #[derive(Default)]
    struct RawEnt {
        is_code_entity: bool,
        types: HashSet<String>,
        rec: EntityRecord,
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
        eco: String,
        pkg: String,
        qname: Option<String>,
    }

    let mut raw_ents: HashMap<String, RawEnt> = HashMap::new();
    let mut raw_exts: HashMap<String, RawExt> = HashMap::new();
    let mut raw_rels: HashMap<String, RawRel> = HashMap::new();
    let mut module_children: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut raw_comm_pairs: HashSet<(String, String)> = HashSet::new();
    let mut verifies_by_target: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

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
                    ext.eco = lit.value().to_string();
                }
            } else if p == p_pkg {
                if let Term::Literal(ref lit) = t.object {
                    ext.pkg = lit.value().to_string();
                }
            } else if p == p_qname
                && let Term::Literal(ref lit) = t.object
            {
                ext.qname = Some(lit.value().to_string());
            }
            continue;
        }

        if p == p_defines {
            if let Term::NamedNode(ref o) = t.object {
                module_children
                    .entry(subj)
                    .or_default()
                    .insert(o.as_str().to_string());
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
                verifies_by_target
                    .entry(o.as_str().to_string())
                    .or_default()
                    .insert(subj);
            }
            continue;
        }

        let entry = raw_ents.entry(subj.clone()).or_insert_with(|| RawEnt {
            rec: EntityRecord {
                iri: subj,
                ..EntityRecord::default()
            },
            ..RawEnt::default()
        });

        if p == RDF_TYPE_IRI {
            if let Term::NamedNode(ref o) = t.object {
                if o.as_str() == cls_code_entity {
                    entry.is_code_entity = true;
                }
                entry.types.insert(o.as_str().to_string());
            }
        } else if p == p_repo_path {
            if let Term::Literal(ref lit) = t.object {
                entry.rec.repo_path = normalize_repo_path(lit.value());
            }
        } else if p == p_qname {
            if let Term::Literal(ref lit) = t.object {
                entry.rec.qualified_name = lit.value().to_string();
            }
        } else if p == p_lang {
            if let Term::Literal(ref lit) = t.object {
                entry.rec.language = lit.value().to_string();
            }
        } else if p == p_vis {
            if let Term::Literal(ref lit) = t.object {
                entry.rec.visibility = lit.value().to_string();
            }
        } else if p == p_sig {
            if let Term::Literal(ref lit) = t.object {
                entry.rec.signature = lit.value().to_string();
            }
        } else if p == p_fp {
            if let Term::Literal(ref lit) = t.object {
                entry.rec.interface_fingerprint = lit.value().to_string();
            }
        } else if p == p_doc_summary {
            if let Term::Literal(ref lit) = t.object {
                let text = lit.value().trim();
                if !text.is_empty() {
                    entry.rec.doc_summary = Some(text.to_string());
                }
            }
        } else if p == p_start_line {
            if let Term::Literal(ref lit) = t.object {
                entry.rec.start_line = lit.value().trim().parse::<u32>().ok();
            }
        } else if p == p_end_line {
            if let Term::Literal(ref lit) = t.object {
                entry.rec.end_line = lit.value().trim().parse::<u32>().ok();
            }
        } else if p == p_parse_err {
            if let Term::Literal(ref lit) = t.object {
                entry.rec.has_parse_error = lit.value() == "true";
            }
        } else if p == p_is_test {
            if let Term::Literal(ref lit) = t.object {
                entry.rec.is_test_entity = lit.value() == "true";
            }
        } else if p == p_role {
            if let Term::NamedNode(ref o) = t.object {
                let role_label = o
                    .as_str()
                    .strip_prefix(GR_NAMESPACE)
                    .unwrap_or(o.as_str())
                    .to_string();
                entry.rec.roles.insert(role_label);
            }
        } else if p == p_contract
            && let Term::Literal(ref lit) = t.object
        {
            entry.rec.contract_keys.insert(lit.value().to_string());
        }
    }

    let mut entities = BTreeMap::new();
    let mut modules = BTreeSet::new();
    for (iri, mut raw) in raw_ents {
        if !raw.is_code_entity && raw.types.is_empty() {
            continue;
        }
        raw.rec.entity_kind = if raw.types.contains(&cls_endpoint) {
            "Endpoint"
        } else if raw.types.contains(&cls_callable) {
            "Callable"
        } else if raw.types.contains(&cls_type) {
            "TypeDefinition"
        } else if raw.types.contains(&cls_datastore) {
            "DataStore"
        } else if raw.types.contains(&cls_module) {
            modules.insert(iri.clone());
            "Module"
        } else {
            "CodeEntity"
        }
        .to_string();
        entities.insert(iri, raw.rec);
    }

    let mut external_symbols = BTreeMap::new();
    let mut external_packages: BTreeMap<String, (String, String, usize)> = BTreeMap::new();
    for iri in ext_iris {
        let raw = raw_exts.remove(&iri).unwrap_or_default();
        let pkg_iri = iri.split('#').next().unwrap_or(&iri).to_string();
        let pkg_entry = external_packages
            .entry(pkg_iri.clone())
            .or_insert_with(|| (raw.eco.clone(), raw.pkg.clone(), 0));
        if raw.qname.is_some() {
            pkg_entry.2 += 1;
        }
        external_symbols.insert(
            iri,
            ExternalSymbolRecord {
                package_iri: pkg_iri,
                ecosystem: raw.eco,
                package_name: raw.pkg,
                qualified_name: raw.qname,
            },
        );
    }

    let mut structural_set = BTreeSet::new();
    for r in raw_rels.into_values() {
        let (Some(src), Some(dst)) = (r.src, r.dst) else {
            continue;
        };
        let conf = r
            .conf
            .unwrap_or_else(|| "resolved".to_string())
            .to_ascii_lowercase();
        if conf == "heuristic" && !include_heuristic {
            continue;
        }
        let kind = r.kind.unwrap_or_else(|| "dependsOn".to_string());
        if kind.eq_ignore_ascii_case("verifies") {
            verifies_by_target
                .entry(dst.clone())
                .or_default()
                .insert(src.clone());
        }
        structural_set.insert(StructuralEdgeRecord {
            source_iri: src,
            target_iri: dst,
            kind,
            confidence: conf,
        });
    }

    let mut contract_set = BTreeSet::new();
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
        let shared = shared_contract_keys(&src_keys, &dst_keys);
        contract_set.insert(ContractEdgeRecord {
            source_iri: src,
            target_iri: dst,
            contract_keys: shared,
        });
    }

    (
        entities,
        modules,
        module_children,
        external_symbols,
        external_packages,
        structural_set.into_iter().collect(),
        contract_set.into_iter().collect(),
        verifies_by_target,
    )
}

fn shared_contract_keys(src_keys: &BTreeSet<String>, dst_keys: &BTreeSet<String>) -> Vec<String> {
    let mut out = BTreeSet::new();
    for s in src_keys {
        if dst_keys.contains(s) {
            out.insert(s.clone());
            continue;
        }
        if let Some((s_method, s_path)) = split_http_key(s) {
            for d in dst_keys {
                if let Some((d_method, d_path)) = split_http_key(d)
                    && s_path == d_path
                    && (s_method.is_none() || d_method.is_none() || s_method == d_method)
                {
                    out.insert(if d_method.is_some() {
                        d.clone()
                    } else {
                        s.clone()
                    });
                }
            }
        }
    }
    out.into_iter().collect()
}

fn split_http_key(key: &str) -> Option<(Option<&str>, &str)> {
    let rest = key.strip_prefix("http:")?;
    if rest.starts_with('/') {
        return Some((None, rest));
    }
    let (method, path) = rest.split_once(':')?;
    if path.starts_with('/') && !method.is_empty() {
        Some((Some(method), path))
    } else {
        None
    }
}
