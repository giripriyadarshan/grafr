//! Per-worktree `.grafr/daemon.json` metadata and local IPC wire protocol.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::store::{GraphQuadCounts, SparqlOutputFormat};

/// Per-worktree runtime metadata stored with `0600` permissions in `.grafr/daemon.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonMetadata {
    pub pid: u32,
    pub port: u16,
    pub socket: PathBuf,
    pub token: String,
}

/// Returns the platform-appropriate local IPC endpoint for a worktree daemon:
/// `.grafr/daemon.sock` on Unix, or a deterministic per-worktree Named Pipe on Windows.
pub fn default_ipc_endpoint(worktree_root: &Path, grafr_dir: &Path) -> PathBuf {
    #[cfg(unix)]
    {
        let _ = worktree_root;
        grafr_dir.join("daemon.sock")
    }
    #[cfg(windows)]
    {
        let _ = grafr_dir;
        let hash = blake3::hash(worktree_root.to_string_lossy().as_bytes()).to_hex();
        PathBuf::from(format!(r"\\.\pipe\grafr-daemon-{}", &hash[..32]))
    }
}

/// Authenticated IPC request envelope sent over `.grafr/daemon.sock` (newline-delimited JSON).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IpcEnvelope {
    pub token: String,
    pub request: IpcRequest,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum IpcRequest {
    Status,
    ReloadCanonical,
    IndexWorktree,
    QuerySparql {
        query: String,
        format: SparqlOutputFormat,
    },
    UpdateSparql {
        update: String,
    },
    /// Upgrades an authenticated `.grafr/daemon.sock` connection into a raw MCP `stdio` JSON-RPC stream.
    McpStdio,
    Shutdown,
}

/// Summary of two-pass structural extraction and Tier-2 materialization into `urn:grafr:graph:actual`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct IndexSummary {
    pub files_indexed: usize,
    pub entities_extracted: usize,
    pub external_symbols: usize,
    pub relations_resolved: usize,
    pub relations_heuristic: usize,
    pub parse_error_modules: usize,
    pub graphs: GraphQuadCounts,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub relocated_entities: BTreeMap<String, String>,
    #[serde(default)]
    pub rewritten_bindings: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub drifted_bindings: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub newly_drifted_bindings: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub restored_bindings: Vec<String>,
}

/// Real-time control-plane event broadcast to `WS /api/v1/events` subscribers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlPlaneEvent {
    pub event: String,
    pub sequence: u64,
    pub payload: serde_json::Value,
}

/// Cached summary of the most recent Three-Stage Verification run on this worktree daemon,
/// powering live `"gate_failed"` badges across `/api/v1/graph/*`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedVerificationSummary {
    pub ran: bool,
    pub passed: bool,
    pub governance_passed: bool,
    pub semantic_passed: bool,
    pub behavioral_passed: bool,
    pub failed_focus_nodes: BTreeSet<String>,
}

/// Live status payload returned by `IpcRequest::Status` and `grafr daemon status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonStatusReport {
    pub running: bool,
    pub worktree: PathBuf,
    pub pid: Option<u32>,
    pub port: Option<u16>,
    pub socket: PathBuf,
    pub uptime_ms: Option<u64>,
    pub graphs: Option<GraphQuadCounts>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "lowercase")]
pub enum IpcResponse {
    Ok { payload: IpcPayload },
    Error { code: String, message: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum IpcPayload {
    DaemonStatus(DaemonStatusReport),
    GraphsReloaded { graphs: GraphQuadCounts },
    WorktreeIndexed(IndexSummary),
    QueryOutput { output: String },
    UpdateApplied { graphs: GraphQuadCounts },
    McpStdioReady,
    ShuttingDown,
}
