//! Tier-3 semantic drift detection, file-move Semantic Binding relocation,
//! BYOK / local Ollama Domain Concept induction, and governed Curation operations.

pub mod backend;
pub mod cli_providers;
pub mod curate;
pub mod drift;
pub mod enrich;
pub mod providers;
pub mod relocation;
pub mod secrets;

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Component, Path};
use std::process::{Command, Stdio};

use grafr_core::adapters::{LlmProviderError, SecretStoreError};
use grafr_core::config::ConfigError;
use grafr_core::daemon::client::DaemonClientError;
use grafr_core::daemon::protocol::IndexSummary;
use grafr_core::daemon::server::WorktreeIndexer;
use grafr_core::iri::GraphKind;
use grafr_core::rdf::RdfError;
use grafr_core::store::{GrafrStore, StoreError};
use grafr_extract::{ExtractError, PolyglotIndexer};
use oxrdf::Triple;
use thiserror::Error;

use crate::drift::reconcile_semantic_drift;
use crate::relocation::{
    build_cached_digests_from_emitted, persist_post_index_digests,
    relocate_moved_semantic_bindings, snapshot_pre_index_digests,
};

#[derive(Debug, Error)]
pub enum SemanticError {
    #[error(transparent)]
    Config(#[from] ConfigError),

    #[error(transparent)]
    Daemon(#[from] DaemonClientError),

    #[error(transparent)]
    Extract(#[from] ExtractError),

    #[error(transparent)]
    Llm(#[from] LlmProviderError),

    #[error(transparent)]
    Secret(#[from] SecretStoreError),

    #[error(transparent)]
    Store(#[from] StoreError),

    #[error(transparent)]
    Rdf(#[from] RdfError),

    #[error("{0}")]
    InvalidInput(String),

    #[error("curation guard blocked mutation: {0}")]
    CurationProtected(String),
}

/// Worktree indexer combining two-pass polyglot structural extraction (`PolyglotIndexer`)
/// with automatic file-move `SemanticBinding` relocation and `InterfaceFingerprint` drift detection.
#[derive(Debug, Default)]
pub struct SemanticIndexer {
    extractor: PolyglotIndexer,
}

impl SemanticIndexer {
    pub fn new() -> Self {
        Self {
            extractor: PolyglotIndexer::new(),
        }
    }

    pub fn index_and_reconcile(
        &self,
        worktree_root: &Path,
        store: &GrafrStore,
    ) -> Result<IndexSummary, SemanticError> {
        let pre_cache = snapshot_pre_index_digests(worktree_root, store)?;
        let (mut summary, emitted_digests) = self
            .extractor
            .index_into_store_with_digests(worktree_root, store)?;
        let current_entities = build_cached_digests_from_emitted(emitted_digests);

        let relocation = relocate_moved_semantic_bindings(store, &pre_cache, &current_entities)?;
        let drift = reconcile_semantic_drift(store)?;
        persist_post_index_digests(worktree_root, pre_cache, &current_entities)?;

        summary.graphs = store.quad_counts()?;
        summary.relocated_entities = relocation.relocated_entities;
        summary.rewritten_bindings = relocation.rewritten_bindings;
        summary.drifted_bindings = drift.drifted_bindings;
        summary.newly_drifted_bindings = drift.newly_drifted_bindings;
        summary.restored_bindings = drift.restored_bindings;
        Ok(summary)
    }
}

impl WorktreeIndexer for SemanticIndexer {
    fn index_worktree(
        &self,
        worktree_root: &Path,
        store: &GrafrStore,
    ) -> Result<IndexSummary, String> {
        self.index_and_reconcile(worktree_root, store)
            .map_err(|err| err.to_string())
    }
}

/// Extracted RDF triple snapshot for the repository's `HEAD` commit, materialized in an
/// ephemeral temporary store without mutating the worktree's `.grafr/db/` or `.grafr/semantic/`.
#[derive(Debug, Default, Clone)]
pub struct BaselineGraphSnapshot {
    pub has_head_commit: bool,
    pub actual_triples: Vec<Triple>,
    pub semantic_triples: Vec<Triple>,
    pub vocabulary_triples: Vec<Triple>,
}

/// Extracts `HEAD` baseline `graph:actual`, `graph:semantic`, and `graph:vocabulary` triples
/// into an isolated temporary `GrafrStore` without touching the working tree's `.grafr/db/`.
pub fn extract_head_baseline_snapshot(
    worktree_root: &Path,
) -> Result<BaselineGraphSnapshot, SemanticError> {
    let head_check = Command::new("git")
        .current_dir(worktree_root)
        .args(["rev-parse", "--verify", "HEAD^{commit}"])
        .output()
        .map_err(|e| SemanticError::Store(StoreError::Io(e)))?;

    if !head_check.status.success() {
        return Ok(BaselineGraphSnapshot::default());
    }
    let commit_sha = String::from_utf8_lossy(&head_check.stdout)
        .trim()
        .to_string();

    let ls_tree = Command::new("git")
        .current_dir(worktree_root)
        .args(["ls-tree", "-r", "-z", &commit_sha])
        .output()
        .map_err(|e| SemanticError::Store(StoreError::Io(e)))?;
    if !ls_tree.status.success() {
        return Err(SemanticError::InvalidInput(format!(
            "git ls-tree failed for HEAD '{commit_sha}': {}",
            String::from_utf8_lossy(&ls_tree.stderr).trim()
        )));
    }

    let mut entries: Vec<(String, String)> = Vec::new();
    for raw_rec in ls_tree.stdout.split(|&b| b == 0) {
        if raw_rec.is_empty() {
            continue;
        }
        let Some(tab_pos) = raw_rec.iter().position(|&b| b == b'\t') else {
            continue;
        };
        let meta = std::str::from_utf8(&raw_rec[..tab_pos]).unwrap_or("");
        let path_str = std::str::from_utf8(&raw_rec[tab_pos + 1..]).unwrap_or("");
        let mut parts = meta.split_whitespace();
        let (Some(mode), Some(obj_type), Some(oid)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if obj_type != "blob" || mode == "120000" {
            continue;
        }
        if !is_safe_baseline_rel_path(path_str) {
            continue;
        }
        entries.push((oid.to_string(), path_str.to_string()));
    }

    let temp_dir = tempfile::tempdir().map_err(|e| SemanticError::Store(StoreError::Io(e)))?;
    if !entries.is_empty() {
        let mut child = Command::new("git")
            .current_dir(worktree_root)
            .args(["cat-file", "--batch"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|e| SemanticError::Store(StoreError::Io(e)))?;

        let mut stdin = child.stdin.take().ok_or_else(|| {
            SemanticError::InvalidInput("failed to open stdin for git cat-file --batch".to_string())
        })?;
        let oids_to_write: Vec<String> = entries.iter().map(|(oid, _)| oid.clone()).collect();
        let writer_handle = std::thread::spawn(move || -> std::io::Result<()> {
            for oid in oids_to_write {
                stdin.write_all(oid.as_bytes())?;
                stdin.write_all(b"\n")?;
            }
            stdin.flush()?;
            Ok(())
        });

        let stdout = child.stdout.take().ok_or_else(|| {
            SemanticError::InvalidInput(
                "failed to open stdout for git cat-file --batch".to_string(),
            )
        })?;
        let mut reader = BufReader::new(stdout);
        let mut header = String::new();

        for (expected_oid, rel_path) in &entries {
            header.clear();
            let n = reader
                .read_line(&mut header)
                .map_err(|e| SemanticError::Store(StoreError::Io(e)))?;
            if n == 0 {
                return Err(SemanticError::InvalidInput(format!(
                    "unexpected EOF from git cat-file --batch while reading {expected_oid}"
                )));
            }
            let trimmed = header.trim_end_matches(['\r', '\n']);
            let mut hparts = trimmed.split_whitespace();
            let _oid = hparts.next();
            let kind = hparts.next().unwrap_or("");
            if kind == "missing" {
                continue;
            }
            let size: usize = hparts.next().and_then(|s| s.parse().ok()).ok_or_else(|| {
                SemanticError::InvalidInput(format!(
                    "unexpected git cat-file --batch header for {expected_oid}: '{trimmed}'"
                ))
            })?;
            if kind != "blob" {
                let mut discard = vec![0u8; size + 1];
                reader
                    .read_exact(&mut discard)
                    .map_err(|e| SemanticError::Store(StoreError::Io(e)))?;
                continue;
            }
            let mut buf = vec![0u8; size];
            reader
                .read_exact(&mut buf)
                .map_err(|e| SemanticError::Store(StoreError::Io(e)))?;
            let mut newline_byte = [0u8; 1];
            reader
                .read_exact(&mut newline_byte)
                .map_err(|e| SemanticError::Store(StoreError::Io(e)))?;

            let dest = temp_dir.path().join(rel_path);
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent).map_err(|e| SemanticError::Store(StoreError::Io(e)))?;
            }
            fs::write(&dest, &buf).map_err(|e| SemanticError::Store(StoreError::Io(e)))?;
        }

        let _ = writer_handle.join();
        let status = child
            .wait()
            .map_err(|e| SemanticError::Store(StoreError::Io(e)))?;
        if !status.success() {
            return Err(SemanticError::InvalidInput(format!(
                "git cat-file --batch exited with {status}"
            )));
        }
    }

    let temp_store = GrafrStore::open_worktree(temp_dir.path())?;
    let indexer = SemanticIndexer::new();
    indexer.index_and_reconcile(temp_dir.path(), &temp_store)?;

    let collect = |kind: GraphKind| -> Result<Vec<Triple>, SemanticError> {
        let quads = temp_store.collect_graph_quads(kind)?;
        Ok(quads
            .into_iter()
            .map(|q| Triple::new(q.subject, q.predicate, q.object))
            .collect())
    };

    Ok(BaselineGraphSnapshot {
        has_head_commit: true,
        actual_triples: collect(GraphKind::Actual)?,
        semantic_triples: collect(GraphKind::Semantic)?,
        vocabulary_triples: collect(GraphKind::Vocabulary)?,
    })
}

fn is_safe_baseline_rel_path(path: &str) -> bool {
    if path.is_empty() || path.contains('\0') {
        return false;
    }
    let normalized = path.replace('\\', "/");
    if normalized.starts_with(".grafr/db/")
        || normalized == ".grafr/daemon.json"
        || normalized == ".grafr/daemon.sock"
        || normalized == ".grafr/daemon.lock"
        || normalized == ".grafr/plan-draft.trig"
    {
        return false;
    }
    Path::new(&normalized)
        .components()
        .all(|c| matches!(c, Component::Normal(_)))
}
