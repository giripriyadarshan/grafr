//! Read & Explicitly Confirmed Update SPARQL Workbench (`POST /api/v1/sparql`).
//!
//! - Executes read-only SPARQL 1.1 queries (`SELECT`, `ASK`, `CONSTRUCT`, `DESCRIBE`) across
//!   all five Named Graphs and extracts `matched_iris` (`urn:grafr:*` items) for UI canvas highlighting.
//! - Executes SPARQL 1.1 Updates ONLY when `confirm_update` (`confirm`) is `true`, strictly rejecting
//!   any mutation targeting `urn:grafr:graph:actual` or `urn:grafr:graph:ontology` or introducing
//!   anonymous RDF blank identifiers (`_:`).

use std::collections::BTreeSet;

use axum::{
    Json,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use grafr_core::iri::{ACTUAL_GRAPH_IRI, ONTOLOGY_GRAPH_IRI, XSD_NAMESPACE, canonical_prefixes};
use grafr_core::rdf::serialize_canonical_turtle;
use grafr_core::store::{GrafrStore, StoreError};
use oxigraph::sparql::{QueryResults, SparqlEvaluator};
use oxrdf::{Literal, NamedOrBlankNode, Term};
use serde::Deserialize;

use crate::ServerState;
use crate::graph::{bad_request, internal_error};

#[derive(Debug, Deserialize)]
pub struct SparqlWorkbenchRequest {
    pub query: String,
    #[serde(default, alias = "confirm")]
    pub confirm_update: bool,
    #[serde(default)]
    pub mode: Option<String>,
}

pub async fn execute_sparql_workbench(
    State(state): State<ServerState>,
    Json(req): Json<SparqlWorkbenchRequest>,
) -> Response {
    let trimmed = req.query.trim().to_string();
    if trimmed.is_empty() {
        return bad_request("`query` must not be empty");
    }

    let forced_mode = match req.mode.as_deref().map(|s| s.trim().to_ascii_lowercase()) {
        None => None,
        Some(m) if m.is_empty() => None,
        Some(m) if m == "query" || m == "read" => Some(false),
        Some(m) if m == "update" || m == "write" => Some(true),
        Some(other) => {
            return bad_request(&format!(
                "invalid SPARQL `mode` '{other}'; expected 'query' or 'update'"
            ));
        }
    };

    let is_update = match forced_mode {
        Some(false) => false,
        Some(true) => true,
        None => {
            if SparqlEvaluator::new().parse_query(&trimmed).is_ok() {
                false
            } else if SparqlEvaluator::new().parse_update(&trimmed).is_ok() {
                true
            } else {
                return bad_request("invalid SPARQL 1.1 query or update syntax");
            }
        }
    };

    let handle = state.handle.clone();
    let confirm = req.confirm_update;

    if is_update {
        if !confirm {
            return (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({
                    "error": "SPARQL Update requires explicit confirmation (`confirm_update: true`)"
                })),
            )
                .into_response();
        }

        if let Some(protected_graph) = references_protected_update_target(&trimmed) {
            return (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({
                    "error": format!(
                        "mutations to protected graph '{protected_graph}' are strictly forbidden"
                    )
                })),
            )
                .into_response();
        }

        let res = tokio::task::spawn_blocking(move || {
            let counts = handle.with_store(true, |store| {
                store
                    .execute_confirmed_update(&trimmed)
                    .map_err(encode_store_error)
            })?;
            handle.broadcast_event(
                "graph_updated",
                serde_json::json!({
                    "graphs": counts,
                }),
            );
            Ok::<_, String>(serde_json::json!({
                "kind": "update",
                "applied": true,
                "graphs": counts,
                "matched_iris": [],
            }))
        })
        .await;

        return match res {
            Ok(Ok(payload)) => (StatusCode::OK, Json(payload)).into_response(),
            Ok(Err(encoded)) => decode_store_error_response(&encoded),
            Err(join_err) => internal_error(&join_err.to_string()),
        };
    }

    let res = tokio::task::spawn_blocking(move || {
        handle.with_store(true, |store| evaluate_read_query_with_matches(store, &trimmed))
    })
    .await;

    match res {
        Ok(Ok(payload)) => (StatusCode::OK, Json(payload)).into_response(),
        Ok(Err(encoded)) => decode_store_error_response(&encoded),
        Err(join_err) => internal_error(&join_err.to_string()),
    }
}

/// Rejects direct `CLEAR`/`DROP`/`LOAD`/`CREATE`/`COPY`/`MOVE`/`ADD`/`INSERT DATA`/`DELETE DATA`
/// statements targeting `urn:grafr:graph:actual` or `urn:grafr:graph:ontology` even when they
/// would otherwise be a no-op (e.g. `CLEAR SILENT GRAPH <urn:grafr:graph:actual>` on an empty store).
fn references_protected_update_target(sparql_update: &str) -> Option<&'static str> {
    let where_split = sparql_update
        .to_ascii_uppercase()
        .find("WHERE")
        .map(|idx| &sparql_update[..idx])
        .unwrap_or(sparql_update);

    [ACTUAL_GRAPH_IRI, ONTOLOGY_GRAPH_IRI]
        .into_iter()
        .find(|&protected| where_split.contains(protected))
}

fn evaluate_read_query_with_matches(
    store: &GrafrStore,
    sparql: &str,
) -> Result<serde_json::Value, String> {
    let prepared = SparqlEvaluator::new()
        .parse_query(sparql)
        .map_err(|e| format!("__bad_req__:SPARQL syntax error: {e}"))?;
    let results = prepared
        .on_store(store.raw_store())
        .execute()
        .map_err(|e| format!("__bad_req__:SPARQL evaluation error: {e}"))?;

    let mut matched_set = BTreeSet::new();
    let collect_iri = |candidate: &str, set: &mut BTreeSet<String>| {
        if candidate.starts_with("urn:grafr:") && !candidate.starts_with("urn:grafr:graph:") {
            set.insert(candidate.to_string());
        }
    };

    let payload = match results {
        QueryResults::Boolean(val) => serde_json::json!({
            "kind": "ask",
            "head": {},
            "boolean": val,
            "matched_iris": [],
        }),
        QueryResults::Solutions(solutions) => {
            let vars: Vec<String> = solutions
                .variables()
                .iter()
                .map(|v| v.as_str().to_string())
                .collect();
            let mut bindings = Vec::new();
            for row in solutions {
                let sol = row.map_err(|e| format!("__bad_req__:SPARQL evaluation error: {e}"))?;
                let mut row_map = serde_json::Map::new();
                for var in &vars {
                    if let Some(term) = sol.get(var.as_str()) {
                        match term {
                            Term::NamedNode(n) => collect_iri(n.as_str(), &mut matched_set),
                            Term::Literal(lit) => collect_iri(lit.value(), &mut matched_set),
                            _ => {}
                        }
                        row_map.insert(var.clone(), term_to_json(term));
                    }
                }
                bindings.push(serde_json::Value::Object(row_map));
            }
            let matched_iris: Vec<String> = matched_set.into_iter().collect();
            serde_json::json!({
                "kind": "select",
                "head": { "vars": vars },
                "results": { "bindings": bindings },
                "matched_iris": matched_iris,
            })
        }
        QueryResults::Graph(graph_iter) => {
            let mut triples = Vec::new();
            let mut json_triples = Vec::new();
            for item in graph_iter {
                let triple =
                    item.map_err(|e| format!("__bad_req__:SPARQL evaluation error: {e}"))?;
                if let NamedOrBlankNode::NamedNode(ref s) = triple.subject {
                    collect_iri(s.as_str(), &mut matched_set);
                }
                collect_iri(triple.predicate.as_str(), &mut matched_set);
                match &triple.object {
                    Term::NamedNode(o) => collect_iri(o.as_str(), &mut matched_set),
                    Term::Literal(lit) => collect_iri(lit.value(), &mut matched_set),
                    _ => {}
                }
                json_triples.push(serde_json::json!({
                    "subject": triple.subject.to_string(),
                    "predicate": triple.predicate.to_string(),
                    "object": triple.object.to_string(),
                }));
                triples.push(triple);
            }
            let turtle = serialize_canonical_turtle(&triples, &canonical_prefixes())
                .unwrap_or_default();
            let matched_iris: Vec<String> = matched_set.into_iter().collect();
            serde_json::json!({
                "kind": "construct",
                "triples": json_triples,
                "turtle": turtle,
                "matched_iris": matched_iris,
            })
        }
    };

    Ok(payload)
}

fn term_to_json(term: &Term) -> serde_json::Value {
    match term {
        Term::NamedNode(node) => serde_json::json!({
            "type": "uri",
            "value": node.as_str(),
        }),
        Term::BlankNode(bnode) => serde_json::json!({
            "type": "bnode",
            "value": bnode.as_str(),
        }),
        Term::Literal(lit) => literal_to_json(lit),
        Term::Triple(triple) => serde_json::json!({
            "type": "triple",
            "value": {
                "subject": triple.subject.to_string(),
                "predicate": triple.predicate.to_string(),
                "object": triple.object.to_string(),
            },
        }),
    }
}

fn literal_to_json(lit: &Literal) -> serde_json::Value {
    let xsd_string = format!("{XSD_NAMESPACE}string");
    if let Some(lang) = lit.language() {
        serde_json::json!({
            "type": "literal",
            "value": lit.value(),
            "xml:lang": lang,
        })
    } else if lit.datatype().as_str() == xsd_string {
        serde_json::json!({
            "type": "literal",
            "value": lit.value(),
        })
    } else {
        serde_json::json!({
            "type": "literal",
            "value": lit.value(),
            "datatype": lit.datatype().as_str(),
        })
    }
}

fn encode_store_error(err: StoreError) -> String {
    match err {
        StoreError::ProtectedGraphMutation(_) => format!("__forbidden__:{err}"),
        StoreError::Rdf(_) | StoreError::SparqlParse(_) | StoreError::SparqlEval(_) => {
            format!("__bad_req__:{err}")
        }
        other => other.to_string(),
    }
}

fn decode_store_error_response(encoded: &str) -> Response {
    if let Some(msg) = encoded.strip_prefix("__forbidden__:") {
        (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": msg })),
        )
            .into_response()
    } else if let Some(msg) = encoded.strip_prefix("__bad_req__:") {
        bad_request(msg)
    } else {
        internal_error(encoded)
    }
}
