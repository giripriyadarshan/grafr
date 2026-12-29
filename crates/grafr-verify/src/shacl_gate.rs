//! SHACL Architectural Invariant evaluation via `shacl-rust` with `Resolved` vs `Heuristic` filtering.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use grafr_core::daemon::client::DaemonClient;
use grafr_core::daemon::protocol::{IpcPayload, IpcRequest};
use grafr_core::daemon::server::WorktreeIndexer;
use grafr_core::iri::{
    GR_NAMESPACE, GraphKind, RDF_TYPE_IRI, SHACL_NAMESPACE, canonical_prefixes, gr_node,
};
use grafr_core::rdf::{parse_canonical_trig, parse_canonical_turtle, serialize_canonical_turtle};
use grafr_core::store::{GrafrStore, SparqlOutputFormat};
use grafr_kernel::curation::should_retain_direct_relation;
use oxrdf::{Graph, NamedNode, NamedOrBlankNode, NamedOrBlankNodeRef, Term, TermRef, Triple};
use shacl_rust::validation::dataset::ValidationDataset;
use shacl_rust::{Path as ShaclPath, PathElement, parse_shapes, sh, validate};

use crate::VerifyBackend;
use crate::plan::{
    EvaluatedPlanOperation, PlanEvalContext, collect_newly_added_public_entities,
    evaluate_change_plan_with_context, summarize_edge_confidence, summarize_test_evidence,
};
use crate::report::{
    EdgeConfidenceSummary, SemanticGateReport, ShaclViolation, TestEvidenceSummary,
    VerificationOptions, VerifyError,
};
use crate::shapes::collect_shape_ttl_files;

/// Pre-extracted snapshot of graph data and SHACL shapes so callers holding a `Mutex<GrafrStore>`
/// can drop the store lock before running SHACL validation and Behavioral Gate commands.
pub struct PreparedSemanticGateInputs {
    pub shapes_files: Vec<String>,
    pub has_shapes: bool,
    pub data_ttl: String,
    pub shapes_ttl: String,
    pub include_heuristic: bool,
    pub filtered_heuristic_relations: usize,
    pub change_plan_operations: usize,
    pub unsatisfied_plan_operations: Vec<EvaluatedPlanOperation>,
    pub test_evidence_summary: TestEvidenceSummary,
    pub edge_confidence_summary: EdgeConfidenceSummary,
    pub desired_triples: Vec<Triple>,
    pub actual_triples: Vec<Triple>,
    pub semantic_triples: Vec<Triple>,
    pub plan_eval_context: PlanEvalContext,
}

pub fn evaluate_semantic_gate(
    worktree_root: &Path,
    daemon_exe: &Path,
    include_heuristic: bool,
    extra_actual_ttl: Option<&Path>,
) -> Result<SemanticGateReport, VerifyError> {
    let client = DaemonClient::for_worktree(worktree_root);
    let backend = VerifyBackend::Daemon {
        client: &client,
        daemon_exe,
    };
    evaluate_semantic_gate_with_backend(
        worktree_root,
        &backend,
        include_heuristic,
        extra_actual_ttl,
    )
}

pub fn evaluate_semantic_gate_with_backend(
    worktree_root: &Path,
    backend: &VerifyBackend<'_>,
    include_heuristic: bool,
    extra_actual_ttl: Option<&Path>,
) -> Result<SemanticGateReport, VerifyError> {
    let prepared =
        prepare_semantic_gate_inputs(worktree_root, backend, include_heuristic, extra_actual_ttl)?;
    execute_prepared_semantic_gate(prepared)
}

pub fn prepare_semantic_gate_inputs(
    worktree_root: &Path,
    backend: &VerifyBackend<'_>,
    include_heuristic: bool,
    extra_actual_ttl: Option<&Path>,
) -> Result<PreparedSemanticGateInputs, VerifyError> {
    let options = VerificationOptions {
        include_heuristic,
        extra_actual_ttl: extra_actual_ttl.map(Path::to_path_buf),
        ..VerificationOptions::default()
    };
    prepare_semantic_gate_inputs_with_options(worktree_root, backend, &options)
}

pub fn prepare_semantic_gate_inputs_with_options(
    worktree_root: &Path,
    backend: &VerifyBackend<'_>,
    options: &VerificationOptions,
) -> Result<PreparedSemanticGateInputs, VerifyError> {
    let include_heuristic = options.include_heuristic;
    let shapes_dir = worktree_root.join(".grafr/shapes");
    let shape_paths = collect_shape_ttl_files(&shapes_dir)?;

    let mut shapes_files = Vec::new();
    let mut all_shape_triples = Vec::new();
    for path in &shape_paths {
        let rel = path
            .strip_prefix(worktree_root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/");
        let raw = fs::read_to_string(path)?;
        let triples = parse_canonical_turtle(&raw, &rel)?;
        shapes_files.push(rel);
        all_shape_triples.extend(triples);
    }

    let desired_path = worktree_root.join(".grafr/desired.trig");
    let desired_empty_on_disk = if desired_path.is_file() {
        let raw = fs::read_to_string(&desired_path)?;
        parse_canonical_trig(&raw, "desired.trig")?.is_empty()
    } else {
        true
    };

    if all_shape_triples.is_empty()
        && desired_empty_on_disk
        && !options.require_bindings
        && options.mode != crate::report::VerificationMode::Affected
    {
        match backend {
            VerifyBackend::Store { store, indexer } => {
                sync_store_worktree(worktree_root, store, *indexer)?;
            }
            VerifyBackend::Daemon { client, daemon_exe } => {
                client.send_or_spawn(daemon_exe, IpcRequest::IndexWorktree)?;
            }
        }
        return Ok(PreparedSemanticGateInputs {
            shapes_files,
            has_shapes: false,
            data_ttl: String::new(),
            shapes_ttl: String::new(),
            include_heuristic,
            filtered_heuristic_relations: 0,
            change_plan_operations: 0,
            unsatisfied_plan_operations: Vec::new(),
            test_evidence_summary: TestEvidenceSummary::default(),
            edge_confidence_summary: EdgeConfidenceSummary::from_counts(0, 0),
            desired_triples: Vec::new(),
            actual_triples: Vec::new(),
            semantic_triples: Vec::new(),
            plan_eval_context: PlanEvalContext::default(),
        });
    }

    // Synchronize canonical RDF files + two-pass actual graph and fetch epistemic graphs.
    let (
        ontology_triples,
        vocabulary_triples,
        semantic_triples,
        mut actual_triples,
        desired_triples,
    ) = match backend {
        VerifyBackend::Store { store, indexer } => {
            sync_and_collect_from_store(worktree_root, store, *indexer)?
        }
        VerifyBackend::Daemon { client, daemon_exe } => {
            client.send_or_spawn(daemon_exe, IpcRequest::IndexWorktree)?;
            let ont = fetch_graph_triples(client, daemon_exe, GraphKind::Ontology)?;
            let voc = fetch_graph_triples(client, daemon_exe, GraphKind::Vocabulary)?;
            let sem = fetch_graph_triples(client, daemon_exe, GraphKind::Semantic)?;
            let act = fetch_graph_triples(client, daemon_exe, GraphKind::Actual)?;
            let des = fetch_graph_triples(client, daemon_exe, GraphKind::Desired)?;
            (ont, voc, sem, act, des)
        }
    };

    if let Some(ref extra_path) = options.extra_actual_ttl {
        let raw = fs::read_to_string(extra_path)?;
        let extra = parse_canonical_turtle(&raw, &extra_path.display().to_string())?;
        actual_triples.extend(extra);
    }

    let req_binding_pred = format!("{GR_NAMESPACE}requireSemanticBinding");
    let plan_needs_bindings = options.require_bindings
        || desired_triples.iter().any(|t| {
            t.predicate.as_str() == req_binding_pred
                && matches!(&t.object, Term::Literal(l) if l.value().trim().eq_ignore_ascii_case("true"))
        });

    let newly_added_public_entities = if plan_needs_bindings {
        collect_newly_added_public_entities(worktree_root, &options.baseline, &actual_triples)
    } else {
        BTreeSet::new()
    };

    let plan_eval_context = PlanEvalContext {
        require_bindings_override: options.require_bindings,
        newly_added_public_entities,
        changed_repo_paths: None,
        allow_governance_edits: options.allow_governance_edits,
        check_test_commands: false,
        command_results: BTreeMap::new(),
    };

    let plan_status = evaluate_change_plan_with_context(
        &desired_triples,
        &actual_triples,
        &semantic_triples,
        include_heuristic,
        &plan_eval_context,
    );
    let test_evidence_summary = summarize_test_evidence(&plan_status);
    let mut focus_entities = BTreeSet::new();
    for op in &plan_status.operations {
        for ep in [
            op.resolved_entity_iri.as_deref(),
            op.resolved_source_iri.as_deref(),
            op.resolved_target_iri.as_deref(),
            op.target_entity.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            focus_entities.insert(ep.to_string());
        }
    }
    let edge_confidence_summary = summarize_edge_confidence(&actual_triples, &focus_entities);

    let change_plan_operations = plan_status.total_operations;
    let unsatisfied_plan_operations: Vec<EvaluatedPlanOperation> = plan_status
        .operations
        .into_iter()
        .filter(|op| !op.satisfied)
        .collect();

    let (normalized_actual, filtered_heuristic_relations) =
        filter_and_normalize_actual_relations(&actual_triples, include_heuristic);

    if all_shape_triples.is_empty() {
        return Ok(PreparedSemanticGateInputs {
            shapes_files,
            has_shapes: false,
            data_ttl: String::new(),
            shapes_ttl: String::new(),
            include_heuristic,
            filtered_heuristic_relations,
            change_plan_operations,
            unsatisfied_plan_operations,
            test_evidence_summary,
            edge_confidence_summary,
            desired_triples,
            actual_triples,
            semantic_triples,
            plan_eval_context,
        });
    }

    let mut merged_data_triples = Vec::with_capacity(
        ontology_triples.len()
            + vocabulary_triples.len()
            + semantic_triples.len()
            + normalized_actual.len(),
    );
    merged_data_triples.extend(ontology_triples);
    merged_data_triples.extend(vocabulary_triples);
    merged_data_triples.extend(semantic_triples.clone());
    merged_data_triples.extend(normalized_actual);

    let prefixes = canonical_prefixes();
    let data_ttl = serialize_canonical_turtle(&merged_data_triples, &prefixes)?;
    let shapes_ttl = serialize_canonical_turtle(&all_shape_triples, &prefixes)?;

    Ok(PreparedSemanticGateInputs {
        shapes_files,
        has_shapes: true,
        data_ttl,
        shapes_ttl,
        include_heuristic,
        filtered_heuristic_relations,
        change_plan_operations,
        unsatisfied_plan_operations,
        test_evidence_summary,
        edge_confidence_summary,
        desired_triples,
        actual_triples,
        semantic_triples,
        plan_eval_context,
    })
}

pub fn execute_prepared_semantic_gate(
    prepared: PreparedSemanticGateInputs,
) -> Result<SemanticGateReport, VerifyError> {
    let violations = if prepared.has_shapes {
        let data_ttl = prepared.data_ttl;
        let shapes_ttl = prepared.shapes_ttl;
        // Run synchronous SHACL validation inside a dedicated OS thread so callers running inside an async
        // Tokio runtime (e.g. MCP/HTTP handlers) never block runtime worker threads.
        std::thread::spawn(move || run_shacl_validation(data_ttl, shapes_ttl))
            .join()
            .map_err(|_| {
                VerifyError::ShaclEngine("SHACL validation worker thread panicked".to_string())
            })??
    } else {
        Vec::new()
    };

    let passed = violations.is_empty() && prepared.unsatisfied_plan_operations.is_empty();

    Ok(SemanticGateReport {
        passed,
        skipped: false,
        shapes_files: prepared.shapes_files,
        include_heuristic: prepared.include_heuristic,
        filtered_heuristic_relations: prepared.filtered_heuristic_relations,
        change_plan_operations: prepared.change_plan_operations,
        unsatisfied_plan_operations: prepared.unsatisfied_plan_operations,
        violations,
        test_evidence_summary: prepared.test_evidence_summary,
        edge_confidence_summary: prepared.edge_confidence_summary,
    })
}

type FiveGraphTriples = (
    Vec<Triple>,
    Vec<Triple>,
    Vec<Triple>,
    Vec<Triple>,
    Vec<Triple>,
);

fn sync_store_worktree(
    worktree_root: &Path,
    store: &GrafrStore,
    indexer: &dyn WorktreeIndexer,
) -> Result<(), VerifyError> {
    store.reload_canonical_graphs()?;
    indexer
        .index_worktree(worktree_root, store)
        .map_err(VerifyError::Index)?;
    Ok(())
}

fn sync_and_collect_from_store(
    worktree_root: &Path,
    store: &GrafrStore,
    indexer: &dyn WorktreeIndexer,
) -> Result<FiveGraphTriples, VerifyError> {
    sync_store_worktree(worktree_root, store, indexer)?;

    let collect = |kind: GraphKind| -> Result<Vec<Triple>, VerifyError> {
        let quads = store.collect_graph_quads(kind)?;
        Ok(quads
            .into_iter()
            .map(|q| Triple::new(q.subject, q.predicate, q.object))
            .collect())
    };

    Ok((
        collect(GraphKind::Ontology)?,
        collect(GraphKind::Vocabulary)?,
        collect(GraphKind::Semantic)?,
        collect(GraphKind::Actual)?,
        collect(GraphKind::Desired)?,
    ))
}

fn fetch_graph_triples(
    client: &DaemonClient,
    daemon_exe: &Path,
    kind: GraphKind,
) -> Result<Vec<Triple>, VerifyError> {
    let query = format!(
        "CONSTRUCT {{ ?s ?p ?o }} WHERE {{ GRAPH <{}> {{ ?s ?p ?o }} }}",
        kind.iri()
    );
    match client.send_or_spawn(
        daemon_exe,
        IpcRequest::QuerySparql {
            query,
            format: SparqlOutputFormat::Turtle,
        },
    )? {
        IpcPayload::QueryOutput { output } => Ok(parse_canonical_turtle(&output, kind.iri())?),
        _ => Err(VerifyError::ShaclEngine(format!(
            "unexpected daemon payload querying {}",
            kind.iri()
        ))),
    }
}

#[derive(Default)]
struct ReifiedRelation {
    source: Option<String>,
    target: Option<String>,
    kind: Option<String>,
    confidence: Option<String>,
}

/// Filters `gr:resolutionConfidence "heuristic"` `StructuralRelation`s out by default (unless
/// `include_heuristic` is `true`), strips any direct convenience edges backed solely by heuristic
/// relations, and materializes direct `gr:dependsOn` / `gr:calls` and module-level dependency
/// rollups for allowed relations.
pub fn filter_and_normalize_actual_relations(
    actual_triples: &[Triple],
    include_heuristic: bool,
) -> (Vec<Triple>, usize) {
    let module_class = format!("{GR_NAMESPACE}Module");
    let ext_symbol_class = format!("{GR_NAMESPACE}ExternalSymbol");
    let structural_rel_class = format!("{GR_NAMESPACE}StructuralRelation");
    let defines_pred = format!("{GR_NAMESPACE}defines");
    let rel_source_pred = format!("{GR_NAMESPACE}relationSource");
    let rel_target_pred = format!("{GR_NAMESPACE}relationTarget");
    let rel_kind_pred = format!("{GR_NAMESPACE}relationKind");
    let res_conf_pred = format!("{GR_NAMESPACE}resolutionConfidence");
    let depends_on_pred = format!("{GR_NAMESPACE}dependsOn");
    let calls_pred = format!("{GR_NAMESPACE}calls");
    let implements_pred = format!("{GR_NAMESPACE}implements");
    let extends_pred = format!("{GR_NAMESPACE}extends");

    let mut known_modules = BTreeSet::new();
    let mut external_symbols = BTreeSet::new();
    let mut entity_to_module: BTreeMap<String, String> = BTreeMap::new();
    let mut relation_iris = BTreeSet::new();

    for t in actual_triples {
        let NamedOrBlankNode::NamedNode(subj) = &t.subject else {
            continue;
        };
        let subj_str = subj.as_str();
        if subj_str.starts_with("urn:grafr:ext:") {
            external_symbols.insert(subj_str.to_string());
        }
        if let Term::NamedNode(obj) = &t.object
            && obj.as_str().starts_with("urn:grafr:ext:")
        {
            external_symbols.insert(obj.as_str().to_string());
        }

        if t.predicate.as_str() == RDF_TYPE_IRI
            && let Term::NamedNode(obj) = &t.object
        {
            if obj.as_str() == module_class {
                known_modules.insert(subj_str.to_string());
            } else if obj.as_str() == ext_symbol_class {
                external_symbols.insert(subj_str.to_string());
            } else if obj.as_str() == structural_rel_class {
                relation_iris.insert(subj_str.to_string());
            }
        } else if t.predicate.as_str() == defines_pred
            && let Term::NamedNode(obj) = &t.object
        {
            entity_to_module.insert(obj.as_str().to_string(), subj_str.to_string());
        }
    }

    for mod_iri in &known_modules {
        entity_to_module.insert(mod_iri.clone(), mod_iri.clone());
    }

    // Fallback entity -> module resolution from deterministic `urn:grafr:entity:<path>#<sym>` IRIs.
    let resolve_enclosing_module = |iri: &str| -> Option<String> {
        if let Some(m) = entity_to_module.get(iri) {
            return Some(m.clone());
        }
        if let Some((module_candidate, _sym)) = iri.split_once('#')
            && known_modules.contains(module_candidate)
        {
            return Some(module_candidate.to_string());
        }
        None
    };

    let mut reified: BTreeMap<String, ReifiedRelation> = BTreeMap::new();
    for rel_iri in &relation_iris {
        reified.insert(rel_iri.clone(), ReifiedRelation::default());
    }

    for t in actual_triples {
        let NamedOrBlankNode::NamedNode(subj) = &t.subject else {
            continue;
        };
        let Some(entry) = reified.get_mut(subj.as_str()) else {
            continue;
        };
        let pred = t.predicate.as_str();
        if pred == rel_source_pred {
            if let Term::NamedNode(n) = &t.object {
                entry.source = Some(n.as_str().to_string());
            }
        } else if pred == rel_target_pred {
            if let Term::NamedNode(n) = &t.object {
                entry.target = Some(n.as_str().to_string());
            }
        } else if pred == rel_kind_pred {
            if let Term::Literal(lit) = &t.object {
                entry.kind = Some(lit.value().to_string());
            } else if let Term::NamedNode(n) = &t.object {
                entry.kind = Some(n.as_str().to_string());
            }
        } else if pred == res_conf_pred
            && let Term::Literal(lit) = &t.object
        {
            entry.confidence = Some(lit.value().to_string());
        }
    }

    let mut excluded_relation_iris = BTreeSet::new();
    let mut heuristic_tainted_pairs = BTreeSet::new();
    let mut supported_pairs = BTreeSet::new();
    let mut heuristic_tainted_implements = BTreeSet::new();
    let mut supported_implements = BTreeSet::new();
    let mut heuristic_tainted_extends = BTreeSet::new();
    let mut supported_extends = BTreeSet::new();
    let mut materialized_triples = Vec::new();
    let depends_on_node = gr_node("dependsOn");
    let calls_node = gr_node("calls");
    let implements_node = gr_node("implements");
    let extends_node = gr_node("extends");

    let mut filtered_heuristic_count = 0usize;

    for (rel_iri, rel) in &reified {
        let is_heuristic = rel
            .confidence
            .as_deref()
            .is_some_and(|c| c.trim().eq_ignore_ascii_case("heuristic"));

        if is_heuristic && !include_heuristic {
            filtered_heuristic_count += 1;
            excluded_relation_iris.insert(rel_iri.clone());
            if let (Some(src), Some(dst)) = (&rel.source, &rel.target) {
                heuristic_tainted_pairs.insert((src.clone(), dst.clone()));
                if kind_is_implements(rel.kind.as_deref()) {
                    heuristic_tainted_implements.insert((src.clone(), dst.clone()));
                }
                if kind_is_extends(rel.kind.as_deref()) {
                    heuristic_tainted_extends.insert((src.clone(), dst.clone()));
                }
                if let Some(mod_src) = resolve_enclosing_module(src) {
                    if let Some(mod_dst) = resolve_enclosing_module(dst)
                        && mod_src != mod_dst
                    {
                        heuristic_tainted_pairs.insert((mod_src.clone(), mod_dst));
                    }
                    if external_symbols.contains(dst) {
                        heuristic_tainted_pairs.insert((mod_src, dst.clone()));
                    }
                }
            }
            continue;
        }

        if let (Some(src), Some(dst)) = (&rel.source, &rel.target)
            && !kind_is_defines(rel.kind.as_deref())
            && let (Ok(src_node), Ok(dst_node)) = (NamedNode::new(src), NamedNode::new(dst))
        {
            supported_pairs.insert((src.clone(), dst.clone()));
            materialized_triples.push(Triple::new(
                src_node.clone(),
                depends_on_node.clone(),
                dst_node.clone(),
            ));
            if kind_is_calls(rel.kind.as_deref()) {
                materialized_triples.push(Triple::new(
                    src_node.clone(),
                    calls_node.clone(),
                    dst_node.clone(),
                ));
            } else if kind_is_implements(rel.kind.as_deref()) {
                supported_implements.insert((src.clone(), dst.clone()));
                materialized_triples.push(Triple::new(
                    src_node.clone(),
                    implements_node.clone(),
                    dst_node.clone(),
                ));
            } else if kind_is_extends(rel.kind.as_deref()) {
                supported_extends.insert((src.clone(), dst.clone()));
                materialized_triples.push(Triple::new(
                    src_node,
                    extends_node.clone(),
                    dst_node.clone(),
                ));
            }

            if let Some(mod_src) = resolve_enclosing_module(src)
                && let Ok(mod_src_node) = NamedNode::new(&mod_src)
            {
                if let Some(mod_dst) = resolve_enclosing_module(dst)
                    && mod_src != mod_dst
                    && let Ok(mod_dst_node) = NamedNode::new(&mod_dst)
                {
                    supported_pairs.insert((mod_src.clone(), mod_dst));
                    materialized_triples.push(Triple::new(
                        mod_src_node.clone(),
                        depends_on_node.clone(),
                        mod_dst_node,
                    ));
                }
                if external_symbols.contains(dst) {
                    supported_pairs.insert((mod_src, dst.clone()));
                    materialized_triples.push(Triple::new(
                        mod_src_node,
                        depends_on_node.clone(),
                        dst_node,
                    ));
                }
            }
        }
    }

    let mut out = Vec::with_capacity(actual_triples.len() + materialized_triples.len());
    for t in actual_triples {
        if let NamedOrBlankNode::NamedNode(subj) = &t.subject
            && excluded_relation_iris.contains(subj.as_str())
        {
            continue;
        }
        if let Term::NamedNode(obj) = &t.object
            && excluded_relation_iris.contains(obj.as_str())
        {
            continue;
        }

        let pred = t.predicate.as_str();
        if pred == implements_pred
            && let (NamedOrBlankNode::NamedNode(subj), Term::NamedNode(obj)) =
                (&t.subject, &t.object)
        {
            let pair = (subj.as_str().to_string(), obj.as_str().to_string());
            if !should_retain_direct_relation(
                include_heuristic,
                heuristic_tainted_implements.contains(&pair),
                supported_implements.contains(&pair),
            ) {
                continue;
            }
        } else if pred == extends_pred
            && let (NamedOrBlankNode::NamedNode(subj), Term::NamedNode(obj)) =
                (&t.subject, &t.object)
        {
            let pair = (subj.as_str().to_string(), obj.as_str().to_string());
            if !should_retain_direct_relation(
                include_heuristic,
                heuristic_tainted_extends.contains(&pair),
                supported_extends.contains(&pair),
            ) {
                continue;
            }
        } else if (pred == depends_on_pred || pred == calls_pred)
            && let (NamedOrBlankNode::NamedNode(subj), Term::NamedNode(obj)) =
                (&t.subject, &t.object)
        {
            let pair = (subj.as_str().to_string(), obj.as_str().to_string());
            if !should_retain_direct_relation(
                include_heuristic,
                heuristic_tainted_pairs.contains(&pair),
                supported_pairs.contains(&pair),
            ) {
                continue;
            }

            // Roll up direct untainted entity dependencies onto enclosing modules.
            if let Some(mod_src) = resolve_enclosing_module(subj.as_str())
                && let Ok(mod_src_node) = NamedNode::new(&mod_src)
            {
                if let Some(mod_dst) = resolve_enclosing_module(obj.as_str())
                    && mod_src != mod_dst
                    && should_retain_direct_relation(
                        include_heuristic,
                        heuristic_tainted_pairs.contains(&(mod_src.clone(), mod_dst.clone())),
                        supported_pairs.contains(&(mod_src.clone(), mod_dst.clone())),
                    )
                    && let Ok(mod_dst_node) = NamedNode::new(&mod_dst)
                {
                    materialized_triples.push(Triple::new(
                        mod_src_node.clone(),
                        depends_on_node.clone(),
                        mod_dst_node,
                    ));
                }
                if external_symbols.contains(obj.as_str())
                    && should_retain_direct_relation(
                        include_heuristic,
                        heuristic_tainted_pairs
                            .contains(&(mod_src.clone(), obj.as_str().to_string())),
                        supported_pairs.contains(&(mod_src, obj.as_str().to_string())),
                    )
                {
                    materialized_triples.push(Triple::new(
                        mod_src_node,
                        depends_on_node.clone(),
                        obj.clone(),
                    ));
                }
            }
        }

        out.push(t.clone());
    }

    out.extend(materialized_triples);
    (out, filtered_heuristic_count)
}

fn kind_is_defines(kind: Option<&str>) -> bool {
    kind.is_some_and(|k| {
        let trimmed = k.trim();
        trimmed.eq_ignore_ascii_case("defines") || trimmed.ends_with("#defines")
    })
}

fn kind_is_calls(kind: Option<&str>) -> bool {
    kind.is_some_and(|k| {
        let trimmed = k.trim();
        trimmed.eq_ignore_ascii_case("calls") || trimmed.ends_with("#calls")
    })
}

fn kind_is_implements(kind: Option<&str>) -> bool {
    kind.is_some_and(|k| {
        let trimmed = k.trim();
        trimmed.eq_ignore_ascii_case("implements") || trimmed.ends_with("#implements")
    })
}

fn kind_is_extends(kind: Option<&str>) -> bool {
    kind.is_some_and(|k| {
        let trimmed = k.trim();
        trimmed.eq_ignore_ascii_case("extends") || trimmed.ends_with("#extends")
    })
}

fn format_term_ref(term: TermRef<'_>) -> String {
    match term {
        TermRef::NamedNode(nn) => nn.as_str().to_string(),
        TermRef::BlankNode(bn) => format!("_:{}", bn.as_str()),
        TermRef::Literal(lit) => lit.to_string(),
    }
}

fn format_named_or_blank_ref(node: NamedOrBlankNodeRef<'_>) -> String {
    match node {
        NamedOrBlankNodeRef::NamedNode(nn) => nn.as_str().to_string(),
        NamedOrBlankNodeRef::BlankNode(bn) => format!("_:{}", bn.as_str()),
    }
}

fn format_path_element(element: &PathElement<'_>) -> String {
    match element {
        PathElement::Iri(iri) => iri.as_str().to_string(),
        PathElement::Inverse(iri) => format!("^({})", iri.as_str()),
        PathElement::ZeroOrMore(inner) => format!("({}*)", format_path_element(inner)),
        PathElement::OneOrMore(inner) => format!("({}+)", format_path_element(inner)),
        PathElement::ZeroOrOne(inner) => format!("({}?)", format_path_element(inner)),
        PathElement::Alternative(alts) => {
            let rendered: Vec<String> = alts.iter().map(format_path_element).collect();
            format!("({})", rendered.join(" | "))
        }
    }
}

fn format_shacl_path(path: &ShaclPath<'_>) -> String {
    let elements = path.get_elements();
    if elements.len() == 1 {
        return format_path_element(&elements[0]);
    }
    let rendered: Vec<String> = elements.iter().map(format_path_element).collect();
    format!("({})", rendered.join(" / "))
}

/// Runs SHACL validation directly from pre-parsed `oxrdf::Triple` slices on a dedicated OS
/// worker thread, avoiding Turtle serialization and re-parsing overhead.
pub fn run_shacl_validation_triples(
    data_triples: Vec<Triple>,
    shape_triples: Vec<Triple>,
) -> Result<Vec<ShaclViolation>, VerifyError> {
    std::thread::spawn(move || {
        let mut data_graph = Graph::new();
        for triple in &data_triples {
            data_graph.insert(triple.as_ref());
        }
        let mut shapes_graph = Graph::new();
        for triple in &shape_triples {
            shapes_graph.insert(triple.as_ref());
        }
        validate_shacl_graphs(data_graph, shapes_graph)
    })
    .join()
    .map_err(|_| VerifyError::ShaclEngine("SHACL validation worker thread panicked".to_string()))?
}

fn validate_shacl_graphs(
    data_graph: Graph,
    shapes_graph: Graph,
) -> Result<Vec<ShaclViolation>, VerifyError> {
    let dataset = ValidationDataset::from_graphs(data_graph, shapes_graph).map_err(|err| {
        VerifyError::ShaclEngine(format!("failed building SHACL validation dataset: {err}"))
    })?;

    let shapes = parse_shapes(dataset.shapes_graph())
        .map_err(|err| VerifyError::ShaclEngine(format!("failed loading SHACL shapes: {err}")))?;

    let report = validate(&dataset, &shapes);
    if *report.get_conforms() {
        return Ok(Vec::new());
    }

    let mut violations = Vec::new();
    for res in report.get_results() {
        if res.severity() != sh::VIOLATION {
            continue;
        }
        let message = res
            .messages()
            .iter()
            .map(|m| m.trim())
            .find(|m| !m.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| "Architectural Invariant violated".to_string());

        let constraint_component = res
            .source_constraint_component()
            .map(|nn| nn.as_str().to_string())
            .unwrap_or_else(|| format!("{SHACL_NAMESPACE}ConstraintComponent"));

        violations.push(ShaclViolation {
            focus_node: format_term_ref(res.focus_node()),
            source_shape: Some(format_named_or_blank_ref(res.source_shape())),
            result_path: res.result_path().map(format_shacl_path),
            value: res.value().map(format_term_ref),
            constraint_component,
            severity: "Violation".to_string(),
            message,
        });
    }
    violations.sort_by(|a, b| {
        a.focus_node
            .cmp(&b.focus_node)
            .then_with(|| a.source_shape.cmp(&b.source_shape))
            .then_with(|| a.message.cmp(&b.message))
    });
    Ok(violations)
}

fn run_shacl_validation(
    data_ttl: String,
    shapes_ttl: String,
) -> Result<Vec<ShaclViolation>, VerifyError> {
    let data_triples = parse_canonical_turtle(&data_ttl, "shacl data graph").map_err(|err| {
        VerifyError::ShaclEngine(format!("failed loading data into SHACL engine: {err}"))
    })?;
    let mut data_graph = Graph::new();
    for triple in &data_triples {
        data_graph.insert(triple.as_ref());
    }

    let shape_triples = parse_canonical_turtle(&shapes_ttl, "shacl shapes graph")
        .map_err(|err| VerifyError::ShaclEngine(format!("failed loading SHACL shapes: {err}")))?;
    let mut shapes_graph = Graph::new();
    for triple in &shape_triples {
        shapes_graph.insert(triple.as_ref());
    }

    validate_shacl_graphs(data_graph, shapes_graph)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shapes::{ForbiddenDependencyTarget, ShapeTemplate, generate_template_triples};
    use grafr_core::scaffold::starter_shacl_triples;

    fn serialize_shapes(triples: &[Triple]) -> String {
        serialize_canonical_turtle(triples, &canonical_prefixes()).expect("serialize shapes")
    }

    #[test]
    fn starter_property_shape_reports_bare_iris_for_min_count_violation() {
        let shapes_ttl = serialize_shapes(&starter_shacl_triples());
        let data_ttl = r#"@prefix gr: <https://grafr.dev/ontology/core#> .
<urn:grafr:binding:missing_concept> a gr:SemanticBinding ;
    gr:subjectEntity <urn:grafr:entity:src/lib.rs#fn_a> .
"#
        .to_string();

        let violations =
            run_shacl_validation(data_ttl, shapes_ttl).expect("SHACL validation should succeed");
        assert_eq!(violations.len(), 1, "unexpected violations: {violations:?}");
        let v = &violations[0];
        assert_eq!(v.focus_node, "urn:grafr:binding:missing_concept");
        assert_eq!(
            v.source_shape.as_deref(),
            Some("https://grafr.dev/ontology/core#SemanticBindingConceptPropertyShape")
        );
        assert_eq!(
            v.result_path.as_deref(),
            Some("https://grafr.dev/ontology/core#boundConcept")
        );
        assert_eq!(
            v.constraint_component,
            "http://www.w3.org/ns/shacl#MinCountConstraintComponent"
        );
        assert_eq!(v.severity, "Violation");
    }

    #[test]
    fn filters_warning_and_info_severities_while_reporting_violations() {
        let shapes_ttl = r#"@prefix gr: <https://grafr.dev/ontology/core#> .
@prefix sh: <http://www.w3.org/ns/shacl#> .

gr:WarnShape a sh:NodeShape ;
    sh:targetClass gr:Module ;
    sh:property gr:WarnRepoPathProp .

gr:WarnRepoPathProp a sh:PropertyShape ;
    sh:severity sh:Warning ;
    sh:path gr:repoPath ;
    sh:minCount 1 .

gr:InfoShape a sh:NodeShape ;
    sh:targetClass gr:Module ;
    sh:property gr:InfoDescProp .

gr:InfoDescProp a sh:PropertyShape ;
    sh:severity sh:Info ;
    sh:path gr:description ;
    sh:minCount 1 .

gr:ErrorShape a sh:NodeShape ;
    sh:targetClass gr:Module ;
    sh:property gr:ErrorLabelProp .

gr:ErrorLabelProp a sh:PropertyShape ;
    sh:severity sh:Violation ;
    sh:path gr:qualifiedName ;
    sh:minCount 1 .
"#
        .to_string();

        let data_ttl = r#"@prefix gr: <https://grafr.dev/ontology/core#> .
<urn:grafr:entity:src/a.rs> a gr:Module .
"#
        .to_string();

        let violations =
            run_shacl_validation(data_ttl, shapes_ttl).expect("SHACL validation should succeed");
        assert_eq!(violations.len(), 1, "unexpected violations: {violations:?}");
        assert_eq!(violations[0].focus_node, "urn:grafr:entity:src/a.rs");
        assert_eq!(
            violations[0].source_shape.as_deref(),
            Some("https://grafr.dev/ontology/core#ErrorLabelProp")
        );
        assert_eq!(violations[0].severity, "Violation");
    }

    #[test]
    fn builtin_sparql_templates_validate_violating_and_conforming_graphs() {
        // 1. NoCircularModules
        let (_, cycle_triples) =
            generate_template_triples(&ShapeTemplate::NoCircularModules).expect("cycle template");
        let cycle_shapes = serialize_shapes(&cycle_triples);
        let cycle_bad = r#"@prefix gr: <https://grafr.dev/ontology/core#> .
<urn:grafr:entity:src/a.rs> a gr:Module ; gr:dependsOn <urn:grafr:entity:src/b.rs> .
<urn:grafr:entity:src/b.rs> a gr:Module ; gr:dependsOn <urn:grafr:entity:src/a.rs> .
"#
        .to_string();
        let cycle_ok = r#"@prefix gr: <https://grafr.dev/ontology/core#> .
<urn:grafr:entity:src/a.rs> a gr:Module ; gr:dependsOn <urn:grafr:entity:src/b.rs> .
<urn:grafr:entity:src/b.rs> a gr:Module .
"#
        .to_string();
        let cycle_violations =
            run_shacl_validation(cycle_bad, cycle_shapes.clone()).expect("validate cycle bad");
        assert_eq!(cycle_violations.len(), 2, "{cycle_violations:?}");
        assert_eq!(cycle_violations[0].focus_node, "urn:grafr:entity:src/a.rs");
        assert_eq!(cycle_violations[1].focus_node, "urn:grafr:entity:src/b.rs");
        assert_eq!(
            cycle_violations[0].message,
            "Circular module dependency detected"
        );
        assert!(
            run_shacl_validation(cycle_ok, cycle_shapes)
                .expect("validate cycle ok")
                .is_empty()
        );

        // 2. ForbidLayerDependency
        let (_, forbid_triples) =
            generate_template_triples(&ShapeTemplate::ForbidLayerDependency {
                from_prefix: "src/domain".to_string(),
                target: ForbiddenDependencyTarget::ModulePrefix("src/infra".to_string()),
            })
            .expect("forbid template");
        let forbid_shapes = serialize_shapes(&forbid_triples);
        let forbid_bad = r#"@prefix gr: <https://grafr.dev/ontology/core#> .
<urn:grafr:entity:src/domain/order.rs> a gr:Module ;
    gr:dependsOn <urn:grafr:entity:src/infra/db.rs> .
<urn:grafr:entity:src/infra/db.rs> a gr:Module .
"#
        .to_string();
        let forbid_ok = r#"@prefix gr: <https://grafr.dev/ontology/core#> .
<urn:grafr:entity:src/app/handler.rs> a gr:Module ;
    gr:dependsOn <urn:grafr:entity:src/infra/db.rs> .
<urn:grafr:entity:src/infra/db.rs> a gr:Module .
"#
        .to_string();
        let forbid_violations =
            run_shacl_validation(forbid_bad, forbid_shapes.clone()).expect("validate forbid bad");
        assert_eq!(forbid_violations.len(), 1, "{forbid_violations:?}");
        assert_eq!(
            forbid_violations[0].focus_node,
            "urn:grafr:entity:src/domain/order.rs"
        );
        assert_eq!(
            forbid_violations[0].message,
            "Forbidden dependency from layer/module 'src/domain' to layer/module 'src/infra'"
        );
        assert!(
            run_shacl_validation(forbid_ok, forbid_shapes)
                .expect("validate forbid ok")
                .is_empty()
        );

        // 3. RequirePublicEndpointCuratedConcept
        let (_, ep_triples) =
            generate_template_triples(&ShapeTemplate::RequirePublicEndpointCuratedConcept)
                .expect("endpoint template");
        let ep_shapes = serialize_shapes(&ep_triples);
        let ep_bad = r#"@prefix gr: <https://grafr.dev/ontology/core#> .
<urn:grafr:entity:src/api.rs#create> a gr:Endpoint ;
    gr:visibility "public" .
"#
        .to_string();
        let ep_ok = r#"@prefix gr: <https://grafr.dev/ontology/core#> .
@prefix skos: <http://www.w3.org/2004/02/skos/core#> .
<urn:grafr:entity:src/api.rs#create> a gr:Endpoint ;
    gr:visibility "public" .
<urn:grafr:concept:orders> a skos:Concept ;
    gr:curationState "curated" .
<urn:grafr:binding:create> a gr:SemanticBinding ;
    gr:subjectEntity <urn:grafr:entity:src/api.rs#create> ;
    gr:boundConcept <urn:grafr:concept:orders> ;
    gr:curationState "curated" .
"#
        .to_string();
        let ep_violations =
            run_shacl_validation(ep_bad, ep_shapes.clone()).expect("validate endpoint bad");
        assert_eq!(ep_violations.len(), 1, "{ep_violations:?}");
        assert_eq!(
            ep_violations[0].focus_node,
            "urn:grafr:entity:src/api.rs#create"
        );
        assert_eq!(
            ep_violations[0].message,
            "Public gr:Endpoint must have a Curated Domain Concept Semantic Binding"
        );
        assert!(
            run_shacl_validation(ep_ok, ep_shapes)
                .expect("validate endpoint ok")
                .is_empty()
        );
    }

    #[test]
    fn run_shacl_validation_triples_matches_turtle_entrypoint() {
        let shape_triples = starter_shacl_triples();
        let shapes_ttl = serialize_shapes(&shape_triples);
        let data_ttl = r#"@prefix gr: <https://grafr.dev/ontology/core#> .
<urn:grafr:binding:missing_concept> a gr:SemanticBinding ;
    gr:subjectEntity <urn:grafr:entity:src/lib.rs#fn_a> .
"#
        .to_string();
        let data_triples = parse_canonical_turtle(&data_ttl, "data").expect("parse data triples");

        let from_ttl = run_shacl_validation(data_ttl, shapes_ttl).expect("turtle SHACL validation");
        let from_triples = run_shacl_validation_triples(data_triples, shape_triples)
            .expect("triple SHACL validation");
        assert_eq!(from_triples, from_ttl);
    }

    #[test]
    fn filters_heuristic_implements_and_extends_edges_by_default() {
        let raw = r#"@prefix gr: <https://grafr.dev/ontology/core#> .
<urn:grafr:entity:src/a.rs#Impl> a gr:TypeDefinition ;
    gr:implements <urn:grafr:entity:src/iface.rs#Trait> ;
    gr:extends <urn:grafr:entity:src/base.rs#Base> .

<urn:grafr:relation:r_impl_heur> a gr:StructuralRelation ;
    gr:relationSource <urn:grafr:entity:src/a.rs#Impl> ;
    gr:relationTarget <urn:grafr:entity:src/iface.rs#Trait> ;
    gr:relationKind "implements" ;
    gr:resolutionConfidence "heuristic" .

<urn:grafr:relation:r_ext_res> a gr:StructuralRelation ;
    gr:relationSource <urn:grafr:entity:src/a.rs#Impl> ;
    gr:relationTarget <urn:grafr:entity:src/base.rs#Base> ;
    gr:relationKind "extends" ;
    gr:resolutionConfidence "resolved" .
"#;
        let triples = parse_canonical_turtle(raw, "inherit").expect("parse");
        let (filtered, count) = filter_and_normalize_actual_relations(&triples, false);
        assert_eq!(count, 1);

        let impl_pred = format!("{GR_NAMESPACE}implements");
        let ext_pred = format!("{GR_NAMESPACE}extends");
        assert!(
            !filtered.iter().any(|t| t.predicate.as_str() == impl_pred),
            "heuristic gr:implements must be stripped when include_heuristic=false"
        );
        assert!(
            filtered.iter().any(|t| t.predicate.as_str() == ext_pred),
            "resolved gr:extends must be retained"
        );

        let (included, count_inc) = filter_and_normalize_actual_relations(&triples, true);
        assert_eq!(count_inc, 0);
        assert!(included.iter().any(|t| t.predicate.as_str() == impl_pred));
        assert!(included.iter().any(|t| t.predicate.as_str() == ext_pred));
    }
}
