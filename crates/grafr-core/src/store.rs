//! Five-Graph Oxigraph quadstore wrapper with write-through canonical RDF serialization.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use grafr_kernel::sparql_guard::{
    SparqlGuardViolation, UpdateOperationSummary, UpdateWriteTarget, validate_update_operations,
};
use oxigraph::model::{
    GraphName, GraphNameRef, Literal, NamedNodeRef, NamedOrBlankNode, Quad, Term, Triple,
};
use oxigraph::sparql::{QueryResults, SparqlEvaluator};
use oxigraph::store::{LoaderError, StorageError, Store, Transaction};
use serde::{Deserialize, Serialize};
use spargebra::algebra::GraphTarget;
use spargebra::term::{
    GraphName as SpGraphName, GraphNamePattern as SpGraphNamePattern,
    NamedOrBlankNode as SpNamedOrBlankNode, Term as SpTerm, TermPattern as SpTermPattern,
};
use spargebra::{GraphUpdateOperation, SparqlParser};
use thiserror::Error;

use crate::iri::{
    GR_NAMESPACE, GraphKind, XSD_NAMESPACE, canonical_prefixes, semantic_shard_for_entity_iri,
};
use crate::rdf::{
    RdfError, atomic_write_str, cmp_quads, parse_canonical_trig, parse_canonical_turtle,
    serialize_canonical_trig, serialize_canonical_turtle, triples_to_named_graph_quads,
    validate_quad_no_blank_nodes,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SparqlOutputFormat {
    Json,
    Table,
    Turtle,
}

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("Oxigraph storage error: {0}")]
    Storage(#[from] StorageError),

    #[error("Oxigraph bulk loader error: {0}")]
    Loader(#[from] LoaderError),

    #[error("I/O error accessing .grafr/: {0}")]
    Io(#[from] std::io::Error),

    #[error(transparent)]
    Rdf(#[from] RdfError),

    #[error("SPARQL syntax error: {0}")]
    SparqlParse(String),

    #[error("SPARQL evaluation error: {0}")]
    SparqlEval(String),

    #[error("SPARQL output serialization error: {0}")]
    OutputFormat(String),

    #[error(
        "mutations to graph '{0}' are forbidden; only vocabulary, semantic, and desired graphs accept write-through updates"
    )]
    ProtectedGraphMutation(String),
}

/// Quad counts across the five Named Graphs in the worktree's Oxigraph cache.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct GraphQuadCounts {
    pub ontology: usize,
    pub vocabulary: usize,
    pub actual: usize,
    pub semantic: usize,
    pub desired: usize,
}

/// Exclusive daemon-owned Oxigraph quadstore paired with write-through `.grafr/` persistence.
pub struct GrafrStore {
    grafr_dir: PathBuf,
    store: Store,
    last_canonical_digests: Mutex<BTreeMap<PathBuf, blake3::Hash>>,
    cached_actual_quad_count: Mutex<Option<usize>>,
}

impl GrafrStore {
    /// Opens the RocksDB-backed Oxigraph cache in `<worktree_root>/.grafr/db/` and loads
    /// all canonical Git-tracked RDF files into their respective Named Graphs.
    pub fn open_worktree(worktree_root: &Path) -> Result<Self, StoreError> {
        let grafr_dir = worktree_root.join(".grafr");
        let db_dir = grafr_dir.join("db");
        fs::create_dir_all(&db_dir)?;

        let store = Store::open(&db_dir)?;
        let this = Self {
            grafr_dir,
            store,
            last_canonical_digests: Mutex::new(BTreeMap::new()),
            cached_actual_quad_count: Mutex::new(None),
        };
        this.reload_canonical_graphs()?;
        Ok(this)
    }

    /// Returns `true` when any Git-tracked canonical RDF file under `.grafr/` (`ontology.ttl`,
    /// `vocabulary.ttl`, `desired.trig`, or `semantic/*.trig`) differs on disk from the daemon's
    /// most recently loaded or atomically written-through state (e.g., after `git switch`,
    /// `git pull`, or `git merge`).
    pub fn canonical_files_changed_on_disk(&self) -> bool {
        let on_disk = compute_canonical_grafr_digests(&self.grafr_dir);
        let recorded = self
            .last_canonical_digests
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        on_disk != *recorded
    }

    fn record_canonical_digests(&self) {
        let on_disk = compute_canonical_grafr_digests(&self.grafr_dir);
        *self
            .last_canonical_digests
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = on_disk;
    }

    /// Underlying Oxigraph store reference (for downstream indexers & validators).
    pub fn raw_store(&self) -> &Store {
        &self.store
    }

    /// Reloads `.grafr/ontology.ttl`, `.grafr/vocabulary.ttl`, `.grafr/desired.trig`, and
    /// `.grafr/semantic/*.trig` into their respective Named Graphs inside Oxigraph.
    pub fn reload_canonical_graphs(&self) -> Result<GraphQuadCounts, StoreError> {
        // 1. Ontology (`urn:grafr:graph:ontology`)
        let ontology_path = self.grafr_dir.join("ontology.ttl");
        let ontology_quads = if ontology_path.is_file() {
            let raw = fs::read_to_string(&ontology_path)?;
            let triples = parse_canonical_turtle(&raw, "ontology.ttl")?;
            triples_to_named_graph_quads(
                &triples,
                NamedNodeRef::new_unchecked(GraphKind::Ontology.iri()),
            )
        } else {
            Vec::new()
        };
        self.replace_named_graph(GraphKind::Ontology, &ontology_quads)?;

        // 2. Vocabulary (`urn:grafr:graph:vocabulary`)
        let vocab_path = self.grafr_dir.join("vocabulary.ttl");
        let vocab_quads = if vocab_path.is_file() {
            let raw = fs::read_to_string(&vocab_path)?;
            let triples = parse_canonical_turtle(&raw, "vocabulary.ttl")?;
            triples_to_named_graph_quads(
                &triples,
                NamedNodeRef::new_unchecked(GraphKind::Vocabulary.iri()),
            )
        } else {
            Vec::new()
        };
        self.replace_named_graph(GraphKind::Vocabulary, &vocab_quads)?;

        // 3. Desired Change Plan (`urn:grafr:graph:desired`)
        let desired_path = self.grafr_dir.join("desired.trig");
        let desired_quads = if desired_path.is_file() {
            let raw = fs::read_to_string(&desired_path)?;
            let parsed = parse_canonical_trig(&raw, "desired.trig")?;
            normalize_quads_into_graph(&parsed, GraphKind::Desired)
        } else {
            Vec::new()
        };
        self.replace_named_graph(GraphKind::Desired, &desired_quads)?;

        // 4. Sharded Semantic Bindings (`urn:grafr:graph:semantic` <- `.grafr/semantic/*.trig`)
        let semantic_dir = self.grafr_dir.join("semantic");
        let mut semantic_quads = Vec::new();
        if semantic_dir.is_dir() {
            let mut entries: Vec<PathBuf> = fs::read_dir(&semantic_dir)?
                .filter_map(|e| e.ok().map(|entry| entry.path()))
                .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("trig"))
                .collect();
            entries.sort();
            for shard_path in entries {
                let raw = fs::read_to_string(&shard_path)?;
                let label = shard_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("semantic/*.trig");
                let parsed = parse_canonical_trig(&raw, label)?;
                semantic_quads.extend(normalize_quads_into_graph(&parsed, GraphKind::Semantic));
            }
        }
        semantic_quads.sort_by(cmp_quads);
        semantic_quads.dedup();
        self.replace_named_graph(GraphKind::Semantic, &semantic_quads)?;
        self.record_canonical_digests();

        self.quad_counts()
    }

    /// Counts quads currently loaded in each of the five Named Graphs without allocating or sorting vectors.
    pub fn quad_counts(&self) -> Result<GraphQuadCounts, StoreError> {
        Ok(GraphQuadCounts {
            ontology: self.count_graph_quads(GraphKind::Ontology)?,
            vocabulary: self.count_graph_quads(GraphKind::Vocabulary)?,
            actual: self.count_graph_quads(GraphKind::Actual)?,
            semantic: self.count_graph_quads(GraphKind::Semantic)?,
            desired: self.count_graph_quads(GraphKind::Desired)?,
        })
    }

    pub fn count_graph_quads(&self, kind: GraphKind) -> Result<usize, StoreError> {
        if kind == GraphKind::Actual
            && let Some(cached) = *self
                .cached_actual_quad_count
                .lock()
                .unwrap_or_else(|p| p.into_inner())
        {
            return Ok(cached);
        }
        let graph_ref = GraphNameRef::NamedNode(NamedNodeRef::new_unchecked(kind.iri()));
        let mut count = 0usize;
        for item in self
            .store
            .quads_for_pattern(None, None, None, Some(graph_ref))
        {
            let _ = item?;
            count += 1;
        }
        if kind == GraphKind::Actual {
            *self
                .cached_actual_quad_count
                .lock()
                .unwrap_or_else(|p| p.into_inner()) = Some(count);
        }
        Ok(count)
    }

    /// Executes a strictly read-only SPARQL 1.1 query (`SELECT`, `ASK`, `CONSTRUCT`, `DESCRIBE`)
    /// across the five Named Graphs.
    pub fn execute_query(
        &self,
        sparql: &str,
        format: SparqlOutputFormat,
    ) -> Result<String, StoreError> {
        let prepared = SparqlEvaluator::new()
            .parse_query(sparql)
            .map_err(|err| StoreError::SparqlParse(err.to_string()))?;
        let results = prepared
            .on_store(&self.store)
            .execute()
            .map_err(|err| StoreError::SparqlEval(err.to_string()))?;

        match format {
            SparqlOutputFormat::Json => format_results_json(results),
            SparqlOutputFormat::Table => format_results_table(results),
            SparqlOutputFormat::Turtle => format_results_turtle(results),
        }
    }

    /// Executes an explicitly confirmed SPARQL 1.1 Update against mutable canonical graphs
    /// (`vocabulary`, `semantic`, `desired`) with transactional rollback on blank nodes or
    /// unauthorized mutations to `ontology`, `actual`, or unnamed graphs, followed by atomic
    /// canonical write-through to `.grafr/`.
    pub fn execute_confirmed_update(
        &self,
        sparql_update: &str,
    ) -> Result<GraphQuadCounts, StoreError> {
        validate_sparql_update_static(sparql_update)?;

        let parsed = SparqlEvaluator::new()
            .parse_update(sparql_update)
            .map_err(|err| StoreError::SparqlParse(err.to_string()))?;

        let actual_ref =
            GraphNameRef::NamedNode(NamedNodeRef::new_unchecked(GraphKind::Actual.iri()));
        let pre_actual_digest = compute_graph_multiset_digest(self.store.quads_for_pattern(
            None,
            None,
            None,
            Some(actual_ref),
        ))?;

        let snap_ontology = self.collect_graph_quads(GraphKind::Ontology)?;
        let snap_vocabulary = self.collect_graph_quads(GraphKind::Vocabulary)?;
        let snap_semantic = self.collect_graph_quads(GraphKind::Semantic)?;
        let snap_desired = self.collect_graph_quads(GraphKind::Desired)?;

        let restore_canonical = || -> Result<(), StoreError> {
            self.store.clear_graph(GraphNameRef::DefaultGraph)?;
            let unknown_graphs: Vec<NamedOrBlankNode> = self
                .store
                .named_graphs()
                .filter_map(|item| match item {
                    Ok(NamedOrBlankNode::NamedNode(n))
                        if GraphKind::from_iri(n.as_str()).is_some() =>
                    {
                        None
                    }
                    Ok(other) => Some(other),
                    Err(_) => None,
                })
                .collect();
            for g in unknown_graphs {
                self.store.remove_named_graph(g.as_ref())?;
            }
            for (kind, quads) in [
                (GraphKind::Ontology, &snap_ontology),
                (GraphKind::Vocabulary, &snap_vocabulary),
                (GraphKind::Semantic, &snap_semantic),
                (GraphKind::Desired, &snap_desired),
            ] {
                self.replace_named_graph(kind, quads)?;
            }
            Ok(())
        };

        let mut tx = self.store.start_transaction()?;
        parsed
            .on_transaction(&mut tx)
            .execute()
            .map_err(|err| StoreError::SparqlEval(err.to_string()))?;

        // Verify zero quads entered the default graph or unknown named graphs, and zero blank nodes exist anywhere.
        if let Some(item) = tx
            .quads_for_pattern(None, None, None, Some(GraphNameRef::DefaultGraph))
            .next()
        {
            let _quad = item?;
            return Err(StoreError::ProtectedGraphMutation(
                "default (unnamed) graph".to_string(),
            ));
        }
        for item in tx.named_graphs() {
            match item? {
                NamedOrBlankNode::BlankNode(_) => {
                    return Err(StoreError::Rdf(RdfError::BlankNodeForbidden {
                        context: "blank graph name in SPARQL update".to_string(),
                    }));
                }
                NamedOrBlankNode::NamedNode(n) => {
                    if GraphKind::from_iri(n.as_str()).is_none() {
                        return Err(StoreError::ProtectedGraphMutation(n.into_string()));
                    }
                }
            }
        }

        let post_ontology = collect_tx_graph_quads(&tx, GraphKind::Ontology)?;
        if post_ontology != snap_ontology {
            return Err(StoreError::ProtectedGraphMutation(
                GraphKind::Ontology.iri().to_string(),
            ));
        }

        let post_actual_digest = compute_graph_multiset_digest(tx.quads_for_pattern(
            None,
            None,
            None,
            Some(actual_ref),
        ))?;
        if post_actual_digest != pre_actual_digest {
            return Err(StoreError::ProtectedGraphMutation(
                GraphKind::Actual.iri().to_string(),
            ));
        }

        let post_vocabulary = collect_tx_graph_quads(&tx, GraphKind::Vocabulary)?;
        let post_semantic = collect_tx_graph_quads(&tx, GraphKind::Semantic)?;
        let post_desired = collect_tx_graph_quads(&tx, GraphKind::Desired)?;

        tx.commit()?;

        let write_res: Result<(), StoreError> = (|| {
            if post_vocabulary != snap_vocabulary {
                self.write_through_vocabulary(&post_vocabulary)?;
            }
            if post_semantic != snap_semantic {
                self.write_through_semantic(&post_semantic)?;
            }
            if post_desired != snap_desired {
                self.write_through_desired(&post_desired)?;
            }
            Ok(())
        })();
        if let Err(err) = write_res {
            let _ = restore_canonical();
            return Err(err);
        }

        Ok(GraphQuadCounts {
            ontology: post_ontology.len(),
            vocabulary: post_vocabulary.len(),
            actual: post_actual_digest.count,
            semantic: post_semantic.len(),
            desired: post_desired.len(),
        })
    }

    /// Flushes all RocksDB memtables and write-ahead logs to SST files on disk.
    pub fn flush(&self) -> Result<(), StoreError> {
        self.store.flush()?;
        Ok(())
    }

    fn actual_digest_path(&self) -> PathBuf {
        self.grafr_dir.join("db").join("actual_quads.blake3")
    }

    /// Removes the cached `urn:grafr:graph:actual` BLAKE3 digest file inside `.grafr/db/`.
    pub fn clear_actual_quads_digest(&self) {
        let _ = fs::remove_file(self.actual_digest_path());
    }

    /// Atomically persists the BLAKE3 digest and quad count of `urn:grafr:graph:actual` inside
    /// `.grafr/db/` (best-effort) and updates the in-memory actual quad count cache.
    pub fn record_actual_quads_digest(&self, digest: &[u8; 32], count: usize) {
        let content = format!("{} {count}\n", blake3::Hash::from_bytes(*digest).to_hex());
        let _ = atomic_write_str(&self.actual_digest_path(), &content);
        *self
            .cached_actual_quad_count
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(count);
    }

    /// Returns `true` when `.grafr/db/actual_quads.blake3` matches `(expected_digest, expected_count)`
    /// AND the actual quad count currently persisted in Oxigraph equals `expected_count`.
    pub fn actual_quads_digest_matches(
        &self,
        expected_digest: &[u8; 32],
        expected_count: usize,
    ) -> Result<bool, StoreError> {
        let Ok(raw) = fs::read_to_string(self.actual_digest_path()) else {
            return Ok(false);
        };
        let mut parts = raw.split_whitespace();
        let (Some(hex), Some(count_str), None) = (parts.next(), parts.next(), parts.next()) else {
            return Ok(false);
        };
        let expected_hex = blake3::Hash::from_bytes(*expected_digest).to_hex();
        if hex != expected_hex.as_str() {
            return Ok(false);
        }
        let Ok(recorded_count) = count_str.parse::<usize>() else {
            return Ok(false);
        };
        if recorded_count != expected_count {
            return Ok(false);
        }
        Ok(self.count_graph_quads(GraphKind::Actual)? == expected_count)
    }

    pub fn replace_named_graph(&self, kind: GraphKind, quads: &[Quad]) -> Result<(), StoreError> {
        for q in quads {
            validate_quad_no_blank_nodes(q, kind.iri())?;
        }
        let normalized = normalize_quads_into_graph(quads, kind);
        if self.collect_graph_quads(kind)? == normalized {
            return Ok(());
        }
        if kind == GraphKind::Actual {
            *self
                .cached_actual_quad_count
                .lock()
                .unwrap_or_else(|p| p.into_inner()) = None;
            self.clear_actual_quads_digest();
        }
        let graph_ref = GraphNameRef::NamedNode(NamedNodeRef::new_unchecked(kind.iri()));
        let mut tx = self.store.start_transaction()?;
        tx.clear_graph(graph_ref)?;
        for q in &normalized {
            tx.insert(q.as_ref());
        }
        tx.commit()?;
        Ok(())
    }

    /// Replaces `urn:grafr:graph:actual` using Oxigraph's batched `BulkLoader` for fast cold
    /// and full-worktree two-pass structural indexing while enforcing zero blank nodes.
    pub fn bulk_replace_actual_graph(&self, quads: &[Quad]) -> Result<(), StoreError> {
        self.bulk_replace_actual_graph_inner(quads, false)
    }

    /// Replaces `urn:grafr:graph:actual` when `quads` are already guaranteed unique in
    /// `urn:grafr:graph:actual`, recording the exact quad count without re-scanning RocksDB.
    pub fn bulk_replace_unique_actual_graph(&self, quads: &[Quad]) -> Result<(), StoreError> {
        self.bulk_replace_actual_graph_inner(quads, true)
    }

    /// Clears the cached `urn:grafr:graph:actual` quad count so the next `count_graph_quads`
    /// or `quad_counts` call recomputes it directly from Oxigraph.
    pub fn invalidate_actual_quad_count(&self) {
        *self
            .cached_actual_quad_count
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = None;
    }

    /// Applies an incremental quad delta (`to_remove` / `to_insert`) to `urn:grafr:graph:actual`
    /// inside a single Oxigraph transaction, enforcing zero blank nodes and updating the cached
    /// `graph:actual` quad count to `next_actual_count`.
    pub fn apply_incremental_actual_diff(
        &self,
        to_remove: &[&Quad],
        to_insert: &[&Quad],
        next_actual_count: usize,
    ) -> Result<(), StoreError> {
        let actual_graph = GraphKind::Actual.named_node();
        let actual_iri = GraphKind::Actual.iri();
        for q in to_insert {
            validate_quad_no_blank_nodes(q, actual_iri)?;
        }

        self.invalidate_actual_quad_count();

        if !to_remove.is_empty() || !to_insert.is_empty() {
            self.clear_actual_quads_digest();
            let mut tx = self.store.start_transaction()?;
            for q in to_remove {
                match &q.graph_name {
                    GraphName::NamedNode(n) if n.as_str() == actual_iri => {
                        tx.remove((*q).as_ref());
                    }
                    _ => {
                        let normalized = Quad::new(
                            q.subject.clone(),
                            q.predicate.clone(),
                            q.object.clone(),
                            actual_graph.clone(),
                        );
                        tx.remove(normalized.as_ref());
                    }
                }
            }
            for q in to_insert {
                match &q.graph_name {
                    GraphName::NamedNode(n) if n.as_str() == actual_iri => {
                        tx.insert((*q).as_ref());
                    }
                    _ => {
                        let normalized = Quad::new(
                            q.subject.clone(),
                            q.predicate.clone(),
                            q.object.clone(),
                            actual_graph.clone(),
                        );
                        tx.insert(normalized.as_ref());
                    }
                }
            }
            tx.commit()?;
        }

        *self
            .cached_actual_quad_count
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(next_actual_count);
        Ok(())
    }

    fn bulk_replace_actual_graph_inner(
        &self,
        quads: &[Quad],
        known_unique_in_actual: bool,
    ) -> Result<(), StoreError> {
        *self
            .cached_actual_quad_count
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = None;
        for q in quads {
            validate_quad_no_blank_nodes(q, GraphKind::Actual.iri())?;
        }
        self.clear_actual_quads_digest();
        let graph_ref =
            GraphNameRef::NamedNode(NamedNodeRef::new_unchecked(GraphKind::Actual.iri()));
        let cleared_existing = self
            .store
            .quads_for_pattern(None, None, None, Some(graph_ref))
            .next()
            .is_some();
        if cleared_existing {
            self.store.clear_graph(graph_ref)?;
        }
        if !quads.is_empty() {
            let actual_graph = GraphKind::Actual.named_node();
            let actual_iri = GraphKind::Actual.iri();
            let mut loader = self.store.bulk_loader();
            loader.load_quads(quads.iter().map(|q| match &q.graph_name {
                GraphName::NamedNode(n) if n.as_str() == actual_iri => q.clone(),
                _ => Quad::new(
                    q.subject.clone(),
                    q.predicate.clone(),
                    q.object.clone(),
                    actual_graph.clone(),
                ),
            }))?;
            loader.commit()?;
        }
        if cleared_existing {
            let _ = self.store.flush();
        }
        if known_unique_in_actual || quads.is_empty() {
            *self
                .cached_actual_quad_count
                .lock()
                .unwrap_or_else(|p| p.into_inner()) = Some(quads.len());
        }
        Ok(())
    }

    /// Executes a deterministic Tier-2 SPARQL 1.1 Update strictly against `urn:grafr:graph:actual`,
    /// rolling back if any blank node is introduced or if any governed/canonical graph is touched.
    pub fn execute_actual_materialization_update(
        &self,
        sparql_update: &str,
    ) -> Result<(), StoreError> {
        *self
            .cached_actual_quad_count
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = None;
        self.clear_actual_quads_digest();
        let snap_ontology = self.collect_graph_quads(GraphKind::Ontology)?;
        let snap_vocabulary = self.collect_graph_quads(GraphKind::Vocabulary)?;
        let snap_actual = self.collect_graph_quads(GraphKind::Actual)?;
        let snap_semantic = self.collect_graph_quads(GraphKind::Semantic)?;
        let snap_desired = self.collect_graph_quads(GraphKind::Desired)?;

        let restore_all = || -> Result<(), StoreError> {
            self.store.clear()?;
            for (kind, quads) in [
                (GraphKind::Ontology, &snap_ontology),
                (GraphKind::Vocabulary, &snap_vocabulary),
                (GraphKind::Actual, &snap_actual),
                (GraphKind::Semantic, &snap_semantic),
                (GraphKind::Desired, &snap_desired),
            ] {
                self.replace_named_graph(kind, quads)?;
            }
            Ok(())
        };

        let parsed = SparqlEvaluator::new()
            .parse_update(sparql_update)
            .map_err(|err| StoreError::SparqlParse(err.to_string()))?;

        if let Err(err) = parsed.on_store(&self.store).execute() {
            let _ = restore_all();
            return Err(StoreError::SparqlEval(err.to_string()));
        }

        for item in self.store.iter() {
            let quad = match item {
                Ok(q) => q,
                Err(e) => {
                    let _ = restore_all();
                    return Err(StoreError::Storage(e));
                }
            };
            if let Err(rdf_err) =
                validate_quad_no_blank_nodes(&quad, "Tier-2 SPARQL materialization")
            {
                let _ = restore_all();
                return Err(StoreError::Rdf(rdf_err));
            }
            match &quad.graph_name {
                GraphName::NamedNode(n) if GraphKind::from_iri(n.as_str()).is_some() => {}
                GraphName::NamedNode(n) => {
                    let bad = n.as_str().to_string();
                    let _ = restore_all();
                    return Err(StoreError::ProtectedGraphMutation(bad));
                }
                _ => {
                    let _ = restore_all();
                    return Err(StoreError::ProtectedGraphMutation(
                        "default (unnamed) graph".to_string(),
                    ));
                }
            }
        }

        for (kind, snap) in [
            (GraphKind::Ontology, &snap_ontology),
            (GraphKind::Vocabulary, &snap_vocabulary),
            (GraphKind::Semantic, &snap_semantic),
            (GraphKind::Desired, &snap_desired),
        ] {
            if &self.collect_graph_quads(kind)? != snap {
                let _ = restore_all();
                return Err(StoreError::ProtectedGraphMutation(kind.iri().to_string()));
            }
        }

        Ok(())
    }

    pub fn collect_graph_quads(&self, kind: GraphKind) -> Result<Vec<Quad>, StoreError> {
        let graph_ref = GraphNameRef::NamedNode(NamedNodeRef::new_unchecked(kind.iri()));
        let mut quads = Vec::new();
        for item in self
            .store
            .quads_for_pattern(None, None, None, Some(graph_ref))
        {
            quads.push(item?);
        }
        quads.sort_by(cmp_quads);
        quads.dedup();
        Ok(quads)
    }

    pub fn write_through_vocabulary(&self, quads: &[Quad]) -> Result<(), StoreError> {
        let triples: Vec<Triple> = quads
            .iter()
            .map(|q| Triple::new(q.subject.clone(), q.predicate.clone(), q.object.clone()))
            .collect();
        let serialized = serialize_canonical_turtle(&triples, &canonical_prefixes())?;
        atomic_write_str(&self.grafr_dir.join("vocabulary.ttl"), &serialized)?;
        self.record_canonical_digests();
        Ok(())
    }

    pub fn write_through_desired(&self, quads: &[Quad]) -> Result<(), StoreError> {
        let normalized = normalize_quads_into_graph(quads, GraphKind::Desired);
        let serialized = serialize_canonical_trig(&normalized, &canonical_prefixes())?;
        atomic_write_str(&self.grafr_dir.join("desired.trig"), &serialized)?;
        self.record_canonical_digests();
        Ok(())
    }

    /// Writes `urn:grafr:graph:semantic` quads atomically across top-level directory shards
    /// `.grafr/semantic/<dir>.trig` and deletes any stale shard files whose bindings were removed.
    pub fn write_through_semantic(&self, quads: &[Quad]) -> Result<(), StoreError> {
        let normalized = normalize_quads_into_graph(quads, GraphKind::Semantic);
        let subject_entity_pred = format!("{GR_NAMESPACE}subjectEntity");

        // Map each SemanticBinding IRI to its `gr:subjectEntity` target CodeEntity IRI.
        let mut binding_to_entity: BTreeMap<String, String> = BTreeMap::new();
        for q in &normalized {
            if q.predicate.as_str() == subject_entity_pred
                && let (NamedOrBlankNode::NamedNode(subj), Term::NamedNode(obj)) =
                    (&q.subject, &q.object)
            {
                binding_to_entity.insert(subj.as_str().to_string(), obj.as_str().to_string());
            }
        }

        let mut shards: BTreeMap<String, Vec<Quad>> = BTreeMap::new();
        for q in normalized {
            let shard_name = match &q.subject {
                NamedOrBlankNode::NamedNode(subj) => {
                    if subj.as_str().starts_with("urn:grafr:entity:") {
                        semantic_shard_for_entity_iri(subj.as_str())
                    } else if let Some(entity_iri) = binding_to_entity.get(subj.as_str()) {
                        semantic_shard_for_entity_iri(entity_iri)
                    } else {
                        "root".to_string()
                    }
                }
                NamedOrBlankNode::BlankNode(_) => {
                    return Err(StoreError::Rdf(RdfError::BlankNodeForbidden {
                        context: "semantic shard assignment".to_string(),
                    }));
                }
            };
            shards.entry(shard_name).or_default().push(q);
        }

        let semantic_dir = self.grafr_dir.join("semantic");
        fs::create_dir_all(&semantic_dir)?;
        let prefixes = canonical_prefixes();

        for (shard_name, shard_quads) in &shards {
            let trig = serialize_canonical_trig(shard_quads, &prefixes)?;
            let shard_path = semantic_dir.join(format!("{shard_name}.trig"));
            atomic_write_str(&shard_path, &trig)?;
        }

        // Remove stale `.trig` shards that no longer have any quads.
        for entry in fs::read_dir(&semantic_dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) == Some("trig")
                && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
                && !shards.contains_key(stem)
            {
                fs::remove_file(&path)?;
            }
        }

        self.record_canonical_digests();
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct GraphMultisetDigest {
    count: usize,
    xor: [u8; 32],
    sum: [u64; 4],
}

fn compute_graph_multiset_digest(
    iter: impl Iterator<Item = Result<Quad, StorageError>>,
) -> Result<GraphMultisetDigest, StoreError> {
    use std::fmt::Write as _;

    let mut count = 0usize;
    let mut xor = [0u8; 32];
    let mut sum = [0u64; 4];
    let mut buf = String::with_capacity(256);

    for item in iter {
        let quad = item?;
        validate_quad_no_blank_nodes(&quad, GraphKind::Actual.iri())?;

        buf.clear();
        let _ = write!(
            buf,
            "{}\0{}\0{}\0{}",
            quad.graph_name, quad.subject, quad.predicate, quad.object
        );
        let hash = *blake3::hash(buf.as_bytes()).as_bytes();
        count += 1;
        for (acc, byte) in xor.iter_mut().zip(hash.iter()) {
            *acc ^= *byte;
        }
        let (chunks, _) = hash.as_chunks::<8>();
        for (lane, chunk) in sum.iter_mut().zip(chunks) {
            let word = u64::from_le_bytes(*chunk);
            *lane = lane.wrapping_add(word);
        }
    }

    Ok(GraphMultisetDigest { count, xor, sum })
}

fn collect_tx_graph_quads(tx: &Transaction<'_>, kind: GraphKind) -> Result<Vec<Quad>, StoreError> {
    let graph_ref = GraphNameRef::NamedNode(NamedNodeRef::new_unchecked(kind.iri()));
    let mut quads = Vec::new();
    for item in tx.quads_for_pattern(None, None, None, Some(graph_ref)) {
        let quad = item?;
        validate_quad_no_blank_nodes(&quad, "SPARQL update")?;
        quads.push(quad);
    }
    quads.sort_by(cmp_quads);
    quads.dedup();
    Ok(quads)
}

/// Statically validates a SPARQL 1.1 Update using `spargebra`'s typed AST and the formally
/// verified `grafr-kernel` update policy before acquiring any store lock or executing writes.
///
/// Rejects mutations targeting `urn:grafr:graph:actual`, `urn:grafr:graph:ontology`, unknown
/// named graphs, the default graph, `ALL`/`NAMED`, dynamic graph variables, and static blank
/// nodes in `INSERT DATA` or `INSERT` templates.
///
/// Note: `spargebra` lowers identity `COPY`/`MOVE`/`ADD` (`X TO X`) to empty `operations`
/// (a semantic no-op performing zero writes), while non-identity `COPY`/`MOVE`/`ADD` lower to
/// `Drop` + `DeleteInsert` (or `DeleteInsert`) targeting both affected graphs.
pub fn validate_sparql_update_static(sparql_update: &str) -> Result<(), StoreError> {
    let parsed = SparqlParser::new()
        .parse_update(sparql_update)
        .map_err(|err| StoreError::SparqlParse(err.to_string()))?;

    let mut ops = Vec::new();
    for operation in &parsed.operations {
        match operation {
            GraphUpdateOperation::InsertData { data } => {
                for quad in data {
                    ops.push(UpdateOperationSummary {
                        target: spargebra_graph_name_target(&quad.graph_name),
                        introduces_blank_node: matches!(
                            quad.subject,
                            SpNamedOrBlankNode::BlankNode(_)
                        ) || matches!(quad.object, SpTerm::BlankNode(_)),
                    });
                }
            }
            GraphUpdateOperation::DeleteData { data } => {
                for quad in data {
                    ops.push(UpdateOperationSummary {
                        target: spargebra_graph_name_target(&quad.graph_name),
                        introduces_blank_node: false,
                    });
                }
            }
            GraphUpdateOperation::DeleteInsert { delete, insert, .. } => {
                for quad in delete {
                    ops.push(UpdateOperationSummary {
                        target: spargebra_graph_name_pattern_target(&quad.graph_name),
                        introduces_blank_node: false,
                    });
                }
                for quad in insert {
                    ops.push(UpdateOperationSummary {
                        target: spargebra_graph_name_pattern_target(&quad.graph_name),
                        introduces_blank_node: matches!(quad.subject, SpTermPattern::BlankNode(_))
                            || matches!(quad.object, SpTermPattern::BlankNode(_)),
                    });
                }
            }
            GraphUpdateOperation::Load { destination, .. } => {
                ops.push(UpdateOperationSummary {
                    target: spargebra_graph_name_target(destination),
                    introduces_blank_node: false,
                });
            }
            GraphUpdateOperation::Clear { graph, .. }
            | GraphUpdateOperation::Drop { graph, .. } => {
                ops.push(UpdateOperationSummary {
                    target: spargebra_graph_target(graph),
                    introduces_blank_node: false,
                });
            }
            GraphUpdateOperation::Create { graph, .. } => {
                ops.push(UpdateOperationSummary {
                    target: UpdateWriteTarget::NamedIri(graph.as_str()),
                    introduces_blank_node: false,
                });
            }
        }
    }

    validate_update_operations(&ops).map_err(|violation| match violation {
        SparqlGuardViolation::ProtectedGraph(target) => StoreError::ProtectedGraphMutation(target),
        SparqlGuardViolation::BlankNodeForbidden => StoreError::Rdf(RdfError::BlankNodeForbidden {
            context: "SPARQL update".to_string(),
        }),
    })
}

fn spargebra_graph_name_target(graph_name: &SpGraphName) -> UpdateWriteTarget<'_> {
    match graph_name {
        SpGraphName::DefaultGraph => UpdateWriteTarget::DefaultGraph,
        SpGraphName::NamedNode(node) => UpdateWriteTarget::NamedIri(node.as_str()),
    }
}

fn spargebra_graph_name_pattern_target(pattern: &SpGraphNamePattern) -> UpdateWriteTarget<'_> {
    match pattern {
        SpGraphNamePattern::DefaultGraph => UpdateWriteTarget::DefaultGraph,
        SpGraphNamePattern::NamedNode(node) => UpdateWriteTarget::NamedIri(node.as_str()),
        SpGraphNamePattern::Variable(_) => UpdateWriteTarget::DynamicVariable,
    }
}

fn spargebra_graph_target(target: &GraphTarget) -> UpdateWriteTarget<'_> {
    match target {
        GraphTarget::DefaultGraph => UpdateWriteTarget::DefaultGraph,
        GraphTarget::AllGraphs => UpdateWriteTarget::AllGraphs,
        GraphTarget::NamedGraphs => UpdateWriteTarget::NamedGraphs,
        GraphTarget::NamedNode(node) => UpdateWriteTarget::NamedIri(node.as_str()),
    }
}

fn compute_canonical_grafr_digests(grafr_dir: &Path) -> BTreeMap<PathBuf, blake3::Hash> {
    let mut map = BTreeMap::new();
    for rel in ["ontology.ttl", "vocabulary.ttl", "desired.trig"] {
        let p = grafr_dir.join(rel);
        if let Ok(bytes) = fs::read(&p) {
            map.insert(PathBuf::from(rel), blake3::hash(&bytes));
        }
    }
    let semantic_dir = grafr_dir.join("semantic");
    if let Ok(entries) = fs::read_dir(&semantic_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) == Some("trig")
                && let Some(fname) = path.file_name().and_then(|s| s.to_str())
                && !fname.starts_with(".tmp")
                && let Ok(bytes) = fs::read(&path)
            {
                map.insert(Path::new("semantic").join(fname), blake3::hash(&bytes));
            }
        }
    }
    map
}

fn normalize_quads_into_graph(quads: &[Quad], kind: GraphKind) -> Vec<Quad> {
    let graph = kind.named_node();
    let mut out: Vec<Quad> = quads
        .iter()
        .map(|q| {
            Quad::new(
                q.subject.clone(),
                q.predicate.clone(),
                q.object.clone(),
                graph.clone(),
            )
        })
        .collect();
    out.sort_by(cmp_quads);
    out.dedup();
    out
}

fn format_results_json(results: QueryResults<'_>) -> Result<String, StoreError> {
    let json_val = match results {
        QueryResults::Boolean(boolean) => serde_json::json!({
            "head": {},
            "boolean": boolean,
        }),
        QueryResults::Solutions(solutions) => {
            let vars: Vec<String> = solutions
                .variables()
                .iter()
                .map(|v| v.as_str().to_string())
                .collect();
            let mut bindings = Vec::new();
            for row in solutions {
                let sol = row.map_err(|err| StoreError::SparqlEval(err.to_string()))?;
                let mut row_map = serde_json::Map::new();
                for var in &vars {
                    if let Some(term) = sol.get(var.as_str()) {
                        row_map.insert(var.clone(), term_to_sparql_json(term));
                    }
                }
                bindings.push(serde_json::Value::Object(row_map));
            }
            serde_json::json!({
                "head": { "vars": vars },
                "results": { "bindings": bindings },
            })
        }
        QueryResults::Graph(graph_iter) => {
            let mut items = Vec::new();
            for item in graph_iter {
                let triple = item.map_err(|err| StoreError::SparqlEval(err.to_string()))?;
                items.push(serde_json::json!({
                    "subject": triple.subject.to_string(),
                    "predicate": triple.predicate.to_string(),
                    "object": triple.object.to_string(),
                }));
            }
            serde_json::json!({ "triples": items })
        }
    };

    let mut out = serde_json::to_string_pretty(&json_val)
        .map_err(|err| StoreError::OutputFormat(err.to_string()))?;
    out.push('\n');
    Ok(out)
}

pub fn term_to_sparql_json(term: &Term) -> serde_json::Value {
    match term {
        Term::NamedNode(node) => serde_json::json!({
            "type": "uri",
            "value": node.as_str(),
        }),
        Term::BlankNode(bnode) => serde_json::json!({
            "type": "bnode",
            "value": bnode.as_str(),
        }),
        Term::Literal(lit) => literal_to_sparql_json(lit),
    }
}

fn literal_to_sparql_json(lit: &Literal) -> serde_json::Value {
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

fn format_results_table(results: QueryResults<'_>) -> Result<String, StoreError> {
    match results {
        QueryResults::Boolean(val) => Ok(format!("{val}\n")),
        QueryResults::Solutions(solutions) => {
            let vars: Vec<String> = solutions
                .variables()
                .iter()
                .map(|v| v.as_str().to_string())
                .collect();
            let mut out = String::new();
            if !vars.is_empty() {
                out.push_str(&vars.join("\t"));
                out.push('\n');
            }
            for row in solutions {
                let sol = row.map_err(|err| StoreError::SparqlEval(err.to_string()))?;
                let cols: Vec<String> = vars
                    .iter()
                    .map(|var| {
                        sol.get(var.as_str())
                            .map(ToString::to_string)
                            .unwrap_or_default()
                    })
                    .collect();
                out.push_str(&cols.join("\t"));
                out.push('\n');
            }
            Ok(out)
        }
        QueryResults::Graph(graph_iter) => {
            let mut triples = Vec::new();
            for item in graph_iter {
                let triple = item.map_err(|err| StoreError::SparqlEval(err.to_string()))?;
                triples.push(triple);
            }
            Ok(serialize_canonical_turtle(&triples, &canonical_prefixes())?)
        }
    }
}

fn format_results_turtle(results: QueryResults<'_>) -> Result<String, StoreError> {
    match results {
        QueryResults::Graph(graph_iter) => {
            let mut triples = Vec::new();
            for item in graph_iter {
                let triple = item.map_err(|err| StoreError::SparqlEval(err.to_string()))?;
                triples.push(triple);
            }
            Ok(serialize_canonical_turtle(&triples, &canonical_prefixes())?)
        }
        _ => Err(StoreError::OutputFormat(
            "Turtle output format is only valid for CONSTRUCT or DESCRIBE queries".to_string(),
        )),
    }
}
