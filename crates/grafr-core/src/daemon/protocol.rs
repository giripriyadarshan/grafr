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
    QuerySparql {
        query: String,
        format: SparqlOutputFormat,
    },
    UpdateSparql {
        update: String,
    },
    Shutdown,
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
    QueryOutput { output: String },
    UpdateApplied { graphs: GraphQuadCounts },
    ShuttingDown,
}
