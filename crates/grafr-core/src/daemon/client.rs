//! Thin auto-spawning IPC client connecting CLI and MCP commands over `.grafr/daemon.sock`.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use thiserror::Error;

use crate::daemon::protocol::{
    DaemonMetadata, DaemonStatusReport, IpcEnvelope, IpcPayload, IpcRequest, IpcResponse,
};

const SPAWN_READY_TIMEOUT: Duration = Duration::from_secs(10);
const IPC_IO_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Error)]
pub enum DaemonClientError {
    #[error("repository at '{0}' is not initialized; run `grafr init` first")]
    NotInitialized(String),

    #[error("timed out waiting for per-worktree background daemon to become ready at '{0}'")]
    StartupTimeout(String),

    #[error("daemon IPC error ({code}): {message}")]
    Remote { code: String, message: String },

    #[error("unexpected IPC response payload from daemon")]
    UnexpectedPayload,

    #[error("I/O error communicating with worktree daemon: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON protocol error communicating with worktree daemon: {0}")]
    Json(#[from] serde_json::Error),
}

pub struct DaemonClient {
    worktree_root: PathBuf,
    grafr_dir: PathBuf,
}

impl DaemonClient {
    pub fn for_worktree(worktree_root: &Path) -> Self {
        let canonical =
            fs::canonicalize(worktree_root).unwrap_or_else(|_| worktree_root.to_path_buf());
        let grafr_dir = canonical.join(".grafr");
        Self {
            worktree_root: canonical,
            grafr_dir,
        }
    }

    pub fn worktree_root(&self) -> &Path {
        &self.worktree_root
    }

    pub fn socket_path(&self) -> PathBuf {
        self.grafr_dir.join("daemon.sock")
    }

    pub fn metadata_path(&self) -> PathBuf {
        self.grafr_dir.join("daemon.json")
    }

    /// Sends a request over `.grafr/daemon.sock`, transparently auto-spawning the background
    /// daemon for this worktree if none is currently running.
    pub fn send_or_spawn(
        &self,
        daemon_exe: &Path,
        request: IpcRequest,
    ) -> Result<IpcPayload, DaemonClientError> {
        if !self.grafr_dir.join("ontology.ttl").is_file() {
            return Err(DaemonClientError::NotInitialized(
                self.worktree_root.display().to_string(),
            ));
        }

        if let Some(payload) = self.try_send_once(&request)? {
            return Ok(payload);
        }

        let mut spawned_child = self.spawn_detached_daemon(daemon_exe)?;
        let deadline = Instant::now() + SPAWN_READY_TIMEOUT;
        let mut backoff = Duration::from_millis(10);

        while Instant::now() < deadline {
            if let Some(ref mut child) = spawned_child {
                let _ = child.try_wait();
            }

            match self.try_send_once(&request) {
                Ok(Some(payload)) => return Ok(payload),
                Ok(None) => {}
                Err(DaemonClientError::Remote { ref code, .. }) if code == "unauthorized" => {
                    // Racing with fresh `daemon.json` publication; retry on next tick.
                }
                Err(err) => return Err(err),
            }

            thread::sleep(backoff);
            backoff = (backoff * 2).min(Duration::from_millis(20));
        }

        Err(DaemonClientError::StartupTimeout(
            self.socket_path().display().to_string(),
        ))
    }

    /// Queries daemon status over `.grafr/daemon.sock` WITHOUT spawning a new daemon if stopped.
    pub fn status_no_spawn(&self) -> Result<DaemonStatusReport, DaemonClientError> {
        match self.try_send_once(&IpcRequest::Status)? {
            Some(IpcPayload::DaemonStatus(report)) => Ok(report),
            Some(_) => Err(DaemonClientError::UnexpectedPayload),
            None => Ok(DaemonStatusReport {
                running: false,
                worktree: self.worktree_root.clone(),
                pid: None,
                port: None,
                socket: self.socket_path(),
                uptime_ms: None,
                graphs: None,
            }),
        }
    }

    /// Gracefully stops the running worktree daemon over `.grafr/daemon.sock` WITHOUT spawning one
    /// if already stopped, waiting until RocksDB closes, metadata is removed, and the daemon exits.
    pub fn stop_no_spawn(&self) -> Result<bool, DaemonClientError> {
        let prior_pid = fs::read_to_string(self.metadata_path())
            .ok()
            .and_then(|s| serde_json::from_str::<DaemonMetadata>(&s).ok())
            .map(|m| m.pid);

        let existed = match self.try_send_once(&IpcRequest::Shutdown)? {
            Some(IpcPayload::ShuttingDown) => true,
            Some(_) => return Err(DaemonClientError::UnexpectedPayload),
            None => {
                // Clean up stale socket/metadata files if left behind by an external SIGKILL.
                let _ = fs::remove_file(self.socket_path());
                let _ = fs::remove_file(self.metadata_path());
                return Ok(false);
            }
        };

        let lock_path = self.grafr_dir.join("daemon.lock");
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let files_gone = !self.socket_path().exists() && !self.metadata_path().exists();
            let lock_free = match fs::OpenOptions::new().read(true).write(true).open(&lock_path) {
                Ok(f) => f.try_lock().is_ok(),
                Err(_) => true,
            };
            let proc_gone = prior_pid.is_none_or(|pid| !is_pid_running(pid));

            if files_gone && lock_free && proc_gone {
                return Ok(existed);
            }
            thread::sleep(Duration::from_millis(10));
        }

        Ok(existed)
    }

    /// Attempts a single IPC call if `.grafr/daemon.json` and `.grafr/daemon.sock` are reachable.
    /// Returns `Ok(None)` if no live daemon is listening.
    fn try_send_once(&self, request: &IpcRequest) -> Result<Option<IpcPayload>, DaemonClientError> {
        let meta_raw = match fs::read_to_string(self.metadata_path()) {
            Ok(s) => s,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(DaemonClientError::Io(err)),
        };
        let meta: DaemonMetadata = match serde_json::from_str(&meta_raw) {
            Ok(m) => m,
            Err(_) => return Ok(None),
        };

        let mut stream = match connect_unix_socket(&self.worktree_root, &meta.socket) {
            Ok(s) => s,
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::NotFound
                        | std::io::ErrorKind::ConnectionRefused
                        | std::io::ErrorKind::ConnectionReset
                ) =>
            {
                return Ok(None);
            }
            Err(err) => return Err(DaemonClientError::Io(err)),
        };

        stream.set_write_timeout(Some(IPC_IO_TIMEOUT))?;
        stream.set_read_timeout(Some(IPC_IO_TIMEOUT))?;

        let envelope = IpcEnvelope {
            token: meta.token,
            request: request.clone(),
        };
        let mut bytes = serde_json::to_vec(&envelope)?;
        bytes.push(b'\n');
        if let Err(err) = stream.write_all(&bytes).and_then(|()| stream.flush()) {
            if matches!(
                err.kind(),
                std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset
            ) {
                return Ok(None);
            }
            return Err(DaemonClientError::Io(err));
        }

        let mut line = String::new();
        let mut reader = BufReader::new(stream);
        let n = match reader.read_line(&mut line) {
            Ok(n) => n,
            Err(err) if err.kind() == std::io::ErrorKind::ConnectionReset => return Ok(None),
            Err(err) => return Err(DaemonClientError::Io(err)),
        };
        if n == 0 {
            return Ok(None);
        }

        let response: IpcResponse = serde_json::from_str(&line)?;
        match response {
            IpcResponse::Ok { payload } => Ok(Some(payload)),
            IpcResponse::Error { code, message } => Err(DaemonClientError::Remote { code, message }),
        }
    }

    fn spawn_detached_daemon(&self, daemon_exe: &Path) -> Result<Option<Child>, DaemonClientError> {
        let mut cmd = Command::new(daemon_exe);
        cmd.current_dir(&self.worktree_root)
            .args([
                "daemon",
                "run",
                "--worktree",
                &self.worktree_root.to_string_lossy(),
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0);

        let child = cmd.spawn()?;
        Ok(Some(child))
    }
}

fn connect_unix_socket(
    worktree_root: &Path,
    socket_path: &Path,
) -> Result<UnixStream, std::io::Error> {
    if socket_path.as_os_str().len() < 100 {
        return UnixStream::connect(socket_path);
    }
    let prev_dir = std::env::current_dir().ok();
    std::env::set_current_dir(worktree_root)?;
    let res = UnixStream::connect(".grafr/daemon.sock");
    if let Some(prev) = prev_dir {
        let _ = std::env::set_current_dir(prev);
    }
    res
}

fn is_pid_running(pid: u32) -> bool {
    let proc_dir = PathBuf::from(format!("/proc/{pid}"));
    if !proc_dir.exists() {
        return false;
    }
    if let Ok(stat) = fs::read_to_string(proc_dir.join("stat"))
        && let Some(rparen) = stat.rfind(')')
        && let Some(state_char) = stat[rparen + 1..].trim_start().chars().next()
        && state_char == 'Z'
    {
        return false;
    }
    true
}
