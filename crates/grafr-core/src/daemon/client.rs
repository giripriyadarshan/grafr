//! Thin auto-spawning IPC client connecting CLI and MCP commands over `.grafr/daemon.sock`.

use std::fs;
use std::io::{BufRead, BufReader, Write};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use thiserror::Error;

use crate::daemon::protocol::{
    DaemonMetadata, DaemonStatusReport, IpcEnvelope, IpcPayload, IpcRequest, IpcResponse,
    default_ipc_endpoint,
};

const SPAWN_READY_TIMEOUT: Duration = Duration::from_secs(10);
const IPC_IO_TIMEOUT: Duration = Duration::from_secs(120);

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
        default_ipc_endpoint(&self.worktree_root, &self.grafr_dir)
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
                #[cfg(unix)]
                let _ = fs::remove_file(self.socket_path());
                let _ = fs::remove_file(self.metadata_path());
                return Ok(false);
            }
        };

        let lock_path = self.grafr_dir.join("daemon.lock");
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            #[cfg(unix)]
            let files_gone = !self.socket_path().exists() && !self.metadata_path().exists();
            #[cfg(not(unix))]
            let files_gone = !self.metadata_path().exists();
            let lock_free = match fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&lock_path)
            {
                Ok(f) => f.try_lock().is_ok(),
                Err(_) => true,
            };
            let proc_gone =
                prior_pid.is_none_or(|pid| pid == std::process::id() || !is_pid_running(pid));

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

        let mut stream = match connect_blocking_ipc(&self.worktree_root, &meta.socket) {
            Ok(Some(s)) => s,
            Ok(None) => return Ok(None),
            Err(err) => return Err(DaemonClientError::Io(err)),
        };

        #[cfg(unix)]
        {
            stream.set_write_timeout(Some(IPC_IO_TIMEOUT))?;
            stream.set_read_timeout(Some(IPC_IO_TIMEOUT))?;
        }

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
            IpcResponse::Error { code, message } => {
                Err(DaemonClientError::Remote { code, message })
            }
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
            .stderr(Stdio::null());

        #[cfg(unix)]
        cmd.process_group(0);
        #[cfg(windows)]
        cmd.creation_flags(0x0000_0200 | 0x0000_0008);

        let child = cmd.spawn()?;
        Ok(Some(child))
    }

    /// Connects to (or auto-spawns) the per-worktree background daemon over `.grafr/daemon.sock`,
    /// upgrades the authenticated IPC socket into an MCP JSON-RPC byte stream, and bridges
    /// process `stdin`/`stdout` without ever opening `.grafr/db/` RocksDB in the client process.
    pub async fn proxy_mcp_stdio(&self, daemon_exe: &Path) -> Result<(), DaemonClientError> {
        use tokio::io::{
            AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader as TokioBufReader,
        };

        let _ = self.send_or_spawn(daemon_exe, IpcRequest::Status)?;

        let meta_raw = fs::read_to_string(self.metadata_path())?;
        let meta: DaemonMetadata = serde_json::from_str(&meta_raw)?;

        let stream = connect_async_ipc(&self.worktree_root, &meta.socket).await?;
        let (read_half, mut write_half) = tokio::io::split(stream);
        let envelope = IpcEnvelope {
            token: meta.token,
            request: IpcRequest::McpStdio,
        };
        let mut handshake = serde_json::to_vec(&envelope)?;
        handshake.push(b'\n');
        write_half.write_all(&handshake).await?;
        write_half.flush().await?;

        let mut buf_reader = TokioBufReader::new(read_half);
        let mut line = String::new();
        let n = buf_reader.read_line(&mut line).await?;
        if n == 0 {
            return Err(DaemonClientError::UnexpectedPayload);
        }
        match serde_json::from_str::<IpcResponse>(&line)? {
            IpcResponse::Ok {
                payload: IpcPayload::McpStdioReady,
            } => {}
            IpcResponse::Ok { .. } => return Err(DaemonClientError::UnexpectedPayload),
            IpcResponse::Error { code, message } => {
                return Err(DaemonClientError::Remote { code, message });
            }
        }

        let stdin_to_daemon = async move {
            let mut stdin = tokio::io::stdin();
            let mut buf = [0u8; 16_384];
            loop {
                match stdin.read(&mut buf).await {
                    Ok(0) => {
                        let _ = write_half.shutdown().await;
                        break;
                    }
                    Ok(count) => {
                        if write_half.write_all(&buf[..count]).await.is_err() {
                            break;
                        }
                        if write_half.flush().await.is_err() {
                            break;
                        }
                    }
                    Err(_) => {
                        let _ = write_half.shutdown().await;
                        break;
                    }
                }
            }
        };

        let daemon_to_stdout = async move {
            let mut stdout = tokio::io::stdout();
            let mut buf = [0u8; 16_384];
            loop {
                match buf_reader.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(count) => {
                        if stdout.write_all(&buf[..count]).await.is_err() {
                            break;
                        }
                        if stdout.flush().await.is_err() {
                            break;
                        }
                    }
                }
            }
        };

        tokio::pin!(stdin_to_daemon);
        tokio::pin!(daemon_to_stdout);

        tokio::select! {
            () = &mut daemon_to_stdout => {}
            () = &mut stdin_to_daemon => {
                // `stdin` hit EOF and closed the socket write half (`write_half.shutdown()`);
                // keep awaiting `daemon_to_stdout` so piped one-shot clients get full responses.
                daemon_to_stdout.await;
            }
        }

        Ok(())
    }
}

#[cfg(unix)]
type BlockingIpcStream = UnixStream;

#[cfg(windows)]
type BlockingIpcStream = fs::File;

#[cfg(unix)]
fn connect_blocking_ipc(
    worktree_root: &Path,
    socket_path: &Path,
) -> Result<Option<BlockingIpcStream>, std::io::Error> {
    match connect_unix_socket(worktree_root, socket_path) {
        Ok(s) => Ok(Some(s)),
        Err(err)
            if matches!(
                err.kind(),
                std::io::ErrorKind::NotFound
                    | std::io::ErrorKind::ConnectionRefused
                    | std::io::ErrorKind::ConnectionReset
            ) =>
        {
            Ok(None)
        }
        Err(err) => Err(err),
    }
}

#[cfg(windows)]
fn connect_blocking_ipc(
    _worktree_root: &Path,
    pipe_name: &Path,
) -> Result<Option<BlockingIpcStream>, std::io::Error> {
    const ERROR_PIPE_BUSY: i32 = 231;
    let deadline = Instant::now() + Duration::from_millis(500);
    loop {
        match fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(pipe_name)
        {
            Ok(file) => return Ok(Some(file)),
            Err(err)
                if err.raw_os_error() == Some(ERROR_PIPE_BUSY) && Instant::now() < deadline =>
            {
                thread::sleep(Duration::from_millis(5));
            }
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
            Err(err) => return Err(err),
        }
    }
}

#[cfg(unix)]
async fn connect_async_ipc(
    worktree_root: &Path,
    socket_path: &Path,
) -> Result<tokio::net::UnixStream, std::io::Error> {
    let std_stream = connect_unix_socket(worktree_root, socket_path)?;
    std_stream.set_read_timeout(None)?;
    std_stream.set_write_timeout(None)?;
    std_stream.set_nonblocking(true)?;
    tokio::net::UnixStream::from_std(std_stream)
}

#[cfg(windows)]
async fn connect_async_ipc(
    _worktree_root: &Path,
    pipe_name: &Path,
) -> Result<tokio::net::windows::named_pipe::NamedPipeClient, std::io::Error> {
    const ERROR_PIPE_BUSY: i32 = 231;
    let deadline = Instant::now() + Duration::from_millis(500);
    loop {
        match tokio::net::windows::named_pipe::ClientOptions::new().open(pipe_name) {
            Ok(client) => return Ok(client),
            Err(err)
                if err.raw_os_error() == Some(ERROR_PIPE_BUSY) && Instant::now() < deadline =>
            {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            Err(err) => return Err(err),
        }
    }
}

#[cfg(unix)]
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
    #[cfg(target_os = "linux")]
    {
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
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        // SAFETY: `kill(pid, 0)` only probes process existence without sending a signal.
        unsafe {
            libc::kill(pid as libc::pid_t, 0) == 0
                || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
        }
    }
    #[cfg(windows)]
    {
        let Ok(out) = Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
            .output()
        else {
            return false;
        };
        let text = String::from_utf8_lossy(&out.stdout);
        text.contains(&format!("\"{pid}\""))
    }
}
