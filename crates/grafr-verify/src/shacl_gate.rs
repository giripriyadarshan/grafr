//! SHACL Architectural Invariant evaluation via `rudof_lib` with `Resolved` vs `Heuristic` filtering.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use grafr_core::daemon::client::DaemonClient;
use grafr_core::daemon::protocol::{IpcPayload, IpcRequest};
use grafr_core::iri::{GR_NAMESPACE, GraphKind, RDF_TYPE_IRI, canonical_prefixes, gr_node};
use grafr_core::rdf::{parse_canonical_turtle, serialize_canonical_turtle};
use grafr_core::store::SparqlOutputFormat;
use oxrdf::{NamedNode, NamedOrBlankNode, Term, Triple};
use rudof_lib::formats::{DataFormat, InputSpec, ShaclFormat, ShaclValidationMode};
use rudof_lib::{Rudof, RudofConfig};
use shacl::types::Severity;

use crate::report::{SemanticGateReport, ShaclViolation, VerifyError};
use crate::shapes::collect_shape_ttl_files;

pub fn evaluate_semantic_gate(
    worktree_root: &Path,
    daemon_exe: &Path,
    include_heuristic: bool,
    extra_actual_ttl: Option<&Path>,
) -> Result<SemanticGateReport, VerifyError> {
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

    if all_shape_triples.is_empty() {
        return Ok(SemanticGateReport {
            passed: true,
            skipped: false,
            shapes_files,
            include_heuristic,
            filtered_heuristic_relations: 0,
            violations: Vec::new(),
        });
    }

    // Synchronize canonical RDF files + two-pass actual graph into the worktree daemon and fetch epistemic graphs.
    let client = DaemonClient::for_worktree(worktree_root);
    client.send_or_spawn(daemon_exe, IpcRequest::IndexWorktree)?;

    let ontology_triples = fetch_graph_triples(&client, daemon_exe, GraphKind::Ontology)?;
    let vocabulary_triples = fetch_graph_triples(&client, daemon_exe, GraphKind::Vocabulary)?;
    let semantic_triples = fetch_graph_triples(&client, daemon_exe, GraphKind::Semantic)?;
    let mut actual_triples = fetch_graph_triples(&client, daemon_exe, GraphKind::Actual)?;

    if let Some(extra_path) = extra_actual_ttl {
        let raw = fs::read_to_string(extra_path)?;
        let extra = parse_canonical_turtle(&raw, &extra_path.display().to_string())?;
        actual_triples.extend(extra);
    }

    let (normalized_actual, filtered_heuristic_relations) =
        filter_and_normalize_actual_relations(&actual_triples, include_heuristic);

    let mut merged_data_triples = Vec::with_capacity(
        ontology_triples.len()
            + vocabulary_triples.len()
            + semantic_triples.len()
            + normalized_actual.len(),
    );
    merged_data_triples.extend(ontology_triples);
    merged_data_triples.extend(vocabulary_triples);
    merged_data_triples.extend(semantic_triples);
    merged_data_triples.extend(normalized_actual);

    let prefixes = canonical_prefixes();
    let data_ttl = serialize_canonical_turtle(&merged_data_triples, &prefixes)?;
    let shapes_ttl = serialize_canonical_turtle(&all_shape_triples, &prefixes)?;

    // Run synchronous `Rudof` inside a dedicated OS thread so callers running inside an async
    // Tokio runtime (e.g. MCP/HTTP handlers) never hit `reqwest::blocking` nested-runtime panics.
    let violations = std::thread::spawn(move || run_rudof_shacl_validation(data_ttl, shapes_ttl))
        .join()
        .map_err(|_| VerifyError::ShaclEngine("SHACL validation worker thread panicked".to_string()))??;

    Ok(SemanticGateReport {
        passed: violations.is_empty(),
        skipped: false,
        shapes_files,
        include_heuristic,
        filtered_heuristic_relations,
        violations,
    })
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
    let mut materialized_triples = Vec::new();
    let depends_on_node = gr_node("dependsOn");
    let calls_node = gr_node("calls");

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
                materialized_triples.push(Triple::new(src_node, calls_node.clone(), dst_node.clone()));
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
        if (pred == depends_on_pred || pred == calls_pred)
            && let (NamedOrBlankNode::NamedNode(subj), Term::NamedNode(obj)) = (&t.subject, &t.object)
        {
            let pair = (subj.as_str().to_string(), obj.as_str().to_string());
            if !include_heuristic
                && heuristic_tainted_pairs.contains(&pair)
                && !supported_pairs.contains(&pair)
            {
                continue;
            }

            // Roll up direct untainted entity dependencies onto enclosing modules.
            if let Some(mod_src) = resolve_enclosing_module(subj.as_str())
                && let Ok(mod_src_node) = NamedNode::new(&mod_src)
            {
                if let Some(mod_dst) = resolve_enclosing_module(obj.as_str())
                    && mod_src != mod_dst
                    && (!heuristic_tainted_pairs.contains(&(mod_src.clone(), mod_dst.clone()))
                        || supported_pairs.contains(&(mod_src.clone(), mod_dst.clone())))
                    && let Ok(mod_dst_node) = NamedNode::new(&mod_dst)
                {
                    materialized_triples.push(Triple::new(
                        mod_src_node.clone(),
                        depends_on_node.clone(),
                        mod_dst_node,
                    ));
                }
                if external_symbols.contains(obj.as_str())
                    && (!heuristic_tainted_pairs
                        .contains(&(mod_src.clone(), obj.as_str().to_string()))
                        || supported_pairs.contains(&(mod_src, obj.as_str().to_string())))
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

fn run_rudof_shacl_validation(
    data_ttl: String,
    shapes_ttl: String,
) -> Result<Vec<ShaclViolation>, VerifyError> {
    let mut rudof = Rudof::new(RudofConfig::default());

    rudof
        .load_data()
        .with_data(&[InputSpec::Str(data_ttl)])
        .with_data_format(&DataFormat::Turtle)
        .execute()
        .map_err(|err| VerifyError::ShaclEngine(format!("failed loading data into SHACL engine: {err}")))?;

    rudof
        .load_shacl_shapes()
        .with_shacl_schema(&InputSpec::Str(shapes_ttl))
        .with_shacl_schema_format(&ShaclFormat::Turtle)
        .execute()
        .map_err(|err| VerifyError::ShaclEngine(format!("failed loading SHACL shapes: {err}")))?;

    rudof
        .validate_shacl()
        .with_shacl_validation_mode(&ShaclValidationMode::Native)
        .execute()
        .map_err(|err| VerifyError::ShaclEngine(format!("failed executing SHACL validation: {err}")))?;

    let report = rudof.shacl_validation_results().ok_or_else(|| {
        VerifyError::ShaclEngine("SHACL validation completed without populating report".to_string())
    })?;

    if report.conforms() {
        return Ok(Vec::new());
    }

    let mut violations = Vec::new();
    for res in report.results() {
        if res.severity() != &Severity::Violation {
            continue;
        }
        let message = res
            .message()
            .get(None)
            .cloned()
            .or_else(|| {
                let rendered = res.message().to_string();
                (!rendered.trim().is_empty()).then_some(rendered)
            })
            .unwrap_or_else(|| "Architectural Invariant violated".to_string());

        violations.push(ShaclViolation {
            focus_node: res.focus_node().to_string(),
            source_shape: res.source().map(ToString::to_string),
            result_path: res.path().map(ToString::to_string),
            value: res.value().map(ToString::to_string),
            constraint_component: res.constraint_component().to_string(),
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
