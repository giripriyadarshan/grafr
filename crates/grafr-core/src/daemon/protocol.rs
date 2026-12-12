//! Per-worktree `.grafr/daemon.json` metadata and local IPC wire protocol.

use std::path::PathBuf;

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
