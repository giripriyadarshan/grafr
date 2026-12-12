//! Shared `GrafrStore` / `DaemonClient` graph access and atomic write-through backend,
//! plus deterministic zero-blank-node W3C PROV-O provenance helpers.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use grafr_core::daemon::client::DaemonClient;
use grafr_core::daemon::protocol::{IpcPayload, IpcRequest};
use grafr_core::daemon::server::DaemonHandle;
use grafr_core::iri::{GraphKind, XSD_NAMESPACE};
use grafr_core::rdf::{
    parse_canonical_turtle, triples_to_named_graph_quads, validate_triple_no_blank_nodes,
};
use grafr_core::store::{GrafrStore, SparqlOutputFormat};
use oxrdf::{Literal, NamedNode, NamedNodeRef, Triple};

use crate::{SemanticError, SemanticIndexer};

/// Unified execution target allowing `grafr-semantic` enrichment and curation functions
/// to run either directly in-process against `&GrafrStore` (MCP / HTTP daemon handlers)
/// or out-of-process over `.grafr/daemon.sock` (`grafr` CLI commands).
pub enum SemanticBackend<'a> {
    Store(&'a GrafrStore),
    DaemonHandle(&'a DaemonHandle),
    Daemon {
        client: &'a DaemonClient,
        daemon_exe: &'a Path,
    },
}

impl<'a> SemanticBackend<'a> {
    pub fn sync_worktree(&self, worktree_root: &Path) -> Result<(), SemanticError> {
        match self {
            Self::Store(store) => {
                store.reload_canonical_graphs()?;
                SemanticIndexer::new().index_and_reconcile(worktree_root, store)?;
                Ok(())
            }
            Self::DaemonHandle(handle) => handle
                .with_store(false, |store| {
                    store
                        .reload_canonical_graphs()
                        .map_err(|e| e.to_string())?;
                    SemanticIndexer::new()
                        .index_and_reconcile(worktree_root, store)
                        .map_err(|e| e.to_string())?;
                    Ok(())
                })
                .map_err(SemanticError::InvalidInput),
            Self::Daemon { client, daemon_exe } => {
                match client.send_or_spawn(daemon_exe, IpcRequest::IndexWorktree)? {
                    IpcPayload::WorktreeIndexed(_) => Ok(()),
                    _ => Err(SemanticError::InvalidInput(
                        "unexpected IPC response while synchronizing worktree index".to_string(),
                    )),
                }
            }
        }
    }

    pub fn fetch_graph_triples(&self, kind: GraphKind) -> Result<Vec<Triple>, SemanticError> {
        match self {
            Self::Store(store) => {
                let quads = store.collect_graph_quads(kind)?;
                Ok(quads
                    .into_iter()
                    .map(|q| Triple::new(q.subject, q.predicate, q.object))
                    .collect())
            }
            Self::DaemonHandle(handle) => handle
                .with_store(false, |store| {
                    let quads = store
                        .collect_graph_quads(kind)
                        .map_err(|e| e.to_string())?;
                    Ok(quads
                        .into_iter()
                        .map(|q| Triple::new(q.subject, q.predicate, q.object))
                        .collect())
                })
                .map_err(SemanticError::InvalidInput),
            Self::Daemon { client, daemon_exe } => {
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
                    IpcPayload::QueryOutput { output } => {
                        Ok(parse_canonical_turtle(&output, kind.iri())?)
                    }
                    _ => Err(SemanticError::InvalidInput(format!(
                        "unexpected IPC response querying {}",
                        kind.iri()
                    ))),
                }
            }
        }
    }

    pub fn commit_vocabulary_and_semantic(
        &self,
        vocab_triples: &[Triple],
        semantic_triples: &[Triple],
    ) -> Result<(), SemanticError> {
        for t in vocab_triples {
            validate_triple_no_blank_nodes(t, GraphKind::Vocabulary.iri())?;
        }
        for t in semantic_triples {
            validate_triple_no_blank_nodes(t, GraphKind::Semantic.iri())?;
        }

        match self {
            Self::Store(store) => commit_triples_to_store(store, vocab_triples, semantic_triples),
            Self::DaemonHandle(handle) => handle
                .with_store(false, |store| {
                    commit_triples_to_store(store, vocab_triples, semantic_triples)
                        .map_err(|e| e.to_string())
                })
                .map_err(SemanticError::InvalidInput),
            Self::Daemon { client, daemon_exe } => {
                let mut update = String::from(
                    "CLEAR SILENT GRAPH <urn:grafr:graph:vocabulary> ;\nCLEAR SILENT GRAPH <urn:grafr:graph:semantic> ;\n",
                );
                if !vocab_triples.is_empty() || !semantic_triples.is_empty() {
                    update.push_str("INSERT DATA {\n");
                    if !vocab_triples.is_empty() {
                        update.push_str("  GRAPH <urn:grafr:graph:vocabulary> {\n");
                        for t in vocab_triples {
                            update.push_str("    ");
                            update.push_str(&t.to_string());
                            update.push_str(" .\n");
                        }
                        update.push_str("  }\n");
                    }
                    if !semantic_triples.is_empty() {
                        update.push_str("  GRAPH <urn:grafr:graph:semantic> {\n");
                        for t in semantic_triples {
                            update.push_str("    ");
                            update.push_str(&t.to_string());
                            update.push_str(" .\n");
                        }
                        update.push_str("  }\n");
                    }
                    update.push_str("}\n");
                }

                match client.send_or_spawn(daemon_exe, IpcRequest::UpdateSparql { update })? {
                    IpcPayload::UpdateApplied { .. } => Ok(()),
                    _ => Err(SemanticError::InvalidInput(
                        "unexpected IPC response committing semantic update".to_string(),
                    )),
                }
            }
        }
    }
}

/// Mints a deterministic W3C PROV-O `prov:Agent` IRI (`urn:grafr:agent:<provider>:<model>`).
fn commit_triples_to_store(
    store: &GrafrStore,
    vocab_triples: &[Triple],
    semantic_triples: &[Triple],
) -> Result<(), SemanticError> {
    let vocab_quads = triples_to_named_graph_quads(
        vocab_triples,
        NamedNodeRef::new_unchecked(GraphKind::Vocabulary.iri()),
    );
    let semantic_quads = triples_to_named_graph_quads(
        semantic_triples,
        NamedNodeRef::new_unchecked(GraphKind::Semantic.iri()),
    );

    let prev_vocab = store.collect_graph_quads(GraphKind::Vocabulary)?;
    let prev_semantic = store.collect_graph_quads(GraphKind::Semantic)?;

    if vocab_quads != prev_vocab {
        store.replace_named_graph(GraphKind::Vocabulary, &vocab_quads)?;
        store.write_through_vocabulary(&vocab_quads)?;
    }
    if semantic_quads != prev_semantic {
        store.replace_named_graph(GraphKind::Semantic, &semantic_quads)?;
        store.write_through_semantic(&semantic_quads)?;
    }
    Ok(())
}

pub fn provenance_agent_iri(provider: &str, model: &str) -> NamedNode {
    let prov = sanitize_urn_segment(provider);
    let mdl = sanitize_urn_segment(model);
    NamedNode::new(format!("urn:grafr:agent:{prov}:{mdl}")).expect("valid prov:Agent IRI")
}

fn sanitize_urn_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | ':') {
            out.push(ch);
        } else {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches(['-', ':']);
    if trimmed.is_empty() {
        "unknown".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Formats current UTC wall-clock time as an `xsd:dateTime` literal (`YYYY-MM-DDTHH:MM:SSZ`).
pub fn current_utc_xsd_datetime() -> Literal {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;

    // Howard Hinnant's civil-from-days algorithm (UTC Gregorian calendar).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };

    let iso = format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z");
    let xsd_dt = NamedNode::new_unchecked(format!("{XSD_NAMESPACE}dateTime"));
    Literal::new_typed_literal(iso, xsd_dt)
}
