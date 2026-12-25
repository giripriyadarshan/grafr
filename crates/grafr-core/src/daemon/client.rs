//! Thin auto-spawning IPC client connecting CLI and MCP commands over `.grafr/daemon.sock`.

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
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

const DEFAULT_SPAWN_READY_TIMEOUT: Duration = Duration::from_secs(90);
const DEFAULT_STOP_WAIT_TIMEOUT: Duration = Duration::from_secs(30);
const IPC_IO_TIMEOUT: Duration = Duration::from_secs(120);

fn spawn_ready_timeout() -> Duration {
    std::env::var("GRAFR_DAEMON_STARTUP_TIMEOUT_MS")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .map(Duration::from_millis)
        .unwrap_or(DEFAULT_SPAWN_READY_TIMEOUT)
}

fn stop_wait_timeout() -> Duration {
    std::env::var("GRAFR_DAEMON_STOP_TIMEOUT_MS")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .map(Duration::from_millis)
        .unwrap_or(DEFAULT_STOP_WAIT_TIMEOUT)
}

#[derive(Debug, Error)]
pub enum DaemonClientError {
    #[error("repository at '{0}' is not initialized; run `grafr init` first")]
    NotInitialized(String),

    #[error("timed out waiting for per-worktree background daemon to become ready at '{0}'")]
    StartupTimeout(String),

    #[error("per-worktree background daemon failed to start ({status}): {detail}")]
    StartupFailed { status: String, detail: String },

    #[error("timed out waiting for per-worktree background daemon (pid={pid}) to stop")]
    StopTimeout { pid: u32 },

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

        let lock_path = self.grafr_dir.join("daemon.lock");
        let mut spawned_child: Option<(Child, Option<File>)> = None;
        let mut spawn_attempts: u8 = 0;
        if !inspect_daemon_lock(&lock_path).held {
            spawned_child = Some(self.spawn_detached_daemon(daemon_exe)?);
            spawn_attempts = 1;
        }
        let deadline = Instant::now() + spawn_ready_timeout();
        let mut backoff = Duration::from_millis(10);

        while Instant::now() < deadline {
            if let Some((ref mut child, ref mut stderr_file)) = spawned_child
                && let Ok(Some(status)) = child.try_wait()
            {
                let mut taken_stderr = stderr_file.take();
                spawned_child = None;
                if !status.success() {
                    match self.try_send_once(&request) {
                        Ok(Some(payload)) => return Ok(payload),
                        Err(DaemonClientError::Remote { ref code, .. })
                            if code == "unauthorized" || code == "shutting_down" => {}
                        Err(err) => return Err(err),
                        Ok(None) => {
                            if !inspect_daemon_lock(&lock_path).held {
                                let detail = read_stderr_snippet(taken_stderr.as_mut());
                                return Err(DaemonClientError::StartupFailed {
                                    status: status.to_string(),
                                    detail,
                                });
                            }
                        }
                    }
                }
            }

            match self.try_send_once(&request) {
                Ok(Some(payload)) => return Ok(payload),
                Ok(None) => {}
                Err(DaemonClientError::Remote { ref code, .. })
                    if code == "unauthorized" || code == "shutting_down" =>
                {
                    // Racing with fresh `daemon.json` publication or graceful teardown; retry.
                }
                Err(err) => return Err(err),
            }

            if spawned_child.is_none()
                && !inspect_daemon_lock(&lock_path).held
                && spawn_attempts < 3
            {
                spawned_child = Some(self.spawn_detached_daemon(daemon_exe)?);
                spawn_attempts += 1;
            }

            thread::sleep(backoff);
            backoff = (backoff * 2).min(Duration::from_millis(20));
        }

        let probe = inspect_daemon_lock(&lock_path);
        let endpoint_desc = if probe.held {
            let pid_str = probe
                .pid
                .map(|p| p.to_string())
                .unwrap_or_else(|| "unknown".to_string());
            let state_str = probe.state.as_deref().unwrap_or("unknown");
            format!(
                "{} (daemon.lock held by pid={pid_str}, state={state_str})",
                self.socket_path().display()
            )
        } else {
            self.socket_path().display().to_string()
        };
        Err(DaemonClientError::StartupTimeout(endpoint_desc))
    }

    /// Sends a single IPC request to an already-running daemon over `.grafr/daemon.sock`
    /// WITHOUT spawning a new daemon if none is reachable.
    pub fn send_no_spawn(
        &self,
        request: &IpcRequest,
    ) -> Result<Option<IpcPayload>, DaemonClientError> {
        self.try_send_once(request)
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
        let lock_path = self.grafr_dir.join("daemon.lock");
        let meta_pid = self.read_metadata_pid();
        let initial_probe = inspect_daemon_lock(&lock_path);
        let mut tracked_pid = meta_pid.or(initial_probe.pid);
        let deadline = Instant::now() + stop_wait_timeout();

        match self.try_send_once(&IpcRequest::Shutdown)? {
            Some(IpcPayload::ShuttingDown) => {
                self.wait_for_daemon_exit(&lock_path, tracked_pid, deadline)?;
                return Ok(true);
            }
            Some(_) => return Err(DaemonClientError::UnexpectedPayload),
            None => {}
        }

        let probe = inspect_daemon_lock(&lock_path);
        if !probe.held {
            // Clean up stale socket/metadata files if left behind by an external SIGKILL.
            #[cfg(unix)]
            let _ = fs::remove_file(self.socket_path());
            let _ = fs::remove_file(self.metadata_path());
            return Ok(false);
        }

        if tracked_pid.is_none() {
            tracked_pid = probe.pid;
        }
        let started = Instant::now();
        let mut signaled = false;

        while Instant::now() < deadline {
            match self.try_send_once(&IpcRequest::Shutdown) {
                Ok(Some(IpcPayload::ShuttingDown)) => {
                    self.wait_for_daemon_exit(&lock_path, tracked_pid, deadline)?;
                    return Ok(true);
                }
                Ok(Some(_)) => return Err(DaemonClientError::UnexpectedPayload),
                Ok(None) | Err(DaemonClientError::Remote { .. }) => {}
                Err(err) => return Err(err),
            }

            let current_probe = inspect_daemon_lock(&lock_path);
            if tracked_pid.is_none() {
                tracked_pid = current_probe.pid;
            }
            let proc_gone =
                tracked_pid.is_none_or(|pid| pid == std::process::id() || !is_pid_running(pid));
            if !current_probe.held && proc_gone {
                #[cfg(unix)]
                let _ = fs::remove_file(self.socket_path());
                let _ = fs::remove_file(self.metadata_path());
                return Ok(true);
            }

            if !signaled
                && current_probe.state.as_deref() != Some("stopping")
                && !self.metadata_path().exists()
                && started.elapsed() >= Duration::from_millis(500)
                && let Some(pid) = current_probe.pid
                && pid != std::process::id()
            {
                send_sigterm_if_other_process(pid);
                signaled = true;
            }

            thread::sleep(Duration::from_millis(10));
        }

        Err(DaemonClientError::StopTimeout {
            pid: tracked_pid.unwrap_or(0),
        })
    }

    fn read_metadata_pid(&self) -> Option<u32> {
        fs::read_to_string(self.metadata_path())
            .ok()
            .and_then(|s| serde_json::from_str::<DaemonMetadata>(&s).ok())
            .map(|m| m.pid)
    }

    fn wait_for_daemon_exit(
        &self,
        lock_path: &Path,
        mut tracked_pid: Option<u32>,
        deadline: Instant,
    ) -> Result<(), DaemonClientError> {
        let is_stopped = |tracked_pid: &mut Option<u32>, proc_gone_fn: &dyn Fn(u32) -> bool| {
            #[cfg(unix)]
            let files_gone = !self.socket_path().exists() && !self.metadata_path().exists();
            #[cfg(not(unix))]
            let files_gone = !self.metadata_path().exists();
            let probe = inspect_daemon_lock(lock_path);
            let current_meta_pid = self.read_metadata_pid();
            if tracked_pid.is_none() {
                *tracked_pid = probe.pid.or(current_meta_pid);
            }
            let proc_gone = tracked_pid.is_none_or(proc_gone_fn);
            let replaced_by_new_daemon = tracked_pid.is_some_and(|prior| {
                let lock_replaced = probe.held && probe.pid.is_some_and(|cur| cur != prior);
                let meta_replaced = current_meta_pid.is_some_and(|cur| cur != prior);
                (lock_replaced || meta_replaced) && proc_gone
            });
            (files_gone && !probe.held && proc_gone) || replaced_by_new_daemon
        };

        loop {
            if is_stopped(&mut tracked_pid, &|pid| {
                pid == std::process::id() || !is_pid_running(pid)
            }) {
                return Ok(());
            }
            if Instant::now() >= deadline {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }

        if let Some(pid) = tracked_pid
            && pid != std::process::id()
        {
            send_sigterm_if_other_process(pid);
            let grace_deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < grace_deadline {
                if is_stopped(&mut tracked_pid, &|p| !is_pid_running(p)) {
                    return Ok(());
                }
                thread::sleep(Duration::from_millis(10));
            }
        }

        Err(DaemonClientError::StopTimeout {
            pid: tracked_pid.unwrap_or(0),
        })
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

    fn spawn_detached_daemon(
        &self,
        daemon_exe: &Path,
    ) -> Result<(Child, Option<File>), DaemonClientError> {
        let stderr_capture = tempfile::tempfile().ok();
        let child_stderr = stderr_capture
            .as_ref()
            .and_then(|f| f.try_clone().ok())
            .map(Stdio::from)
            .unwrap_or_else(Stdio::null);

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
            .stderr(child_stderr);

        #[cfg(unix)]
        cmd.process_group(0);
        #[cfg(windows)]
        cmd.creation_flags(0x0000_0200 | 0x0000_0008);

        let child = cmd.spawn()?;
        Ok((child, stderr_capture))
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

struct LockProbe {
    held: bool,
    pid: Option<u32>,
    state: Option<String>,
}

fn inspect_daemon_lock(lock_path: &Path) -> LockProbe {
    if !lock_path.exists() {
        return LockProbe {
            held: false,
            pid: None,
            state: None,
        };
    }

    let held = match fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(lock_path)
    {
        Ok(file) => match file.try_lock() {
            Ok(()) => {
                drop(file);
                false
            }
            Err(fs::TryLockError::WouldBlock) => true,
            Err(fs::TryLockError::Error(_)) => false,
        },
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
        Err(_) => false,
    };

    let (pid, state) = if held {
        parse_lock_metadata(lock_path)
    } else {
        (None, None)
    };
    LockProbe { held, pid, state }
}

fn parse_lock_metadata(lock_path: &Path) -> (Option<u32>, Option<String>) {
    let Ok(raw) = fs::read_to_string(lock_path) else {
        return (None, None);
    };
    let mut pid = None;
    let mut state = None;
    for line in raw.lines() {
        if let Some(val) = line.strip_prefix("pid=") {
            pid = val.trim().parse::<u32>().ok();
        } else if let Some(val) = line.strip_prefix("state=") {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                state = Some(trimmed.to_string());
            }
        }
    }
    (pid, state)
}

fn read_stderr_snippet(stderr_file: Option<&mut File>) -> String {
    let Some(file) = stderr_file else {
        return "daemon exited without diagnostic output".to_string();
    };
    let _ = file.seek(SeekFrom::Start(0));
    let mut buf = Vec::new();
    let _ = file.take(4096).read_to_end(&mut buf);
    let text = String::from_utf8_lossy(&buf).trim().to_string();
    if text.is_empty() {
        "daemon exited without diagnostic output".to_string()
    } else {
        text
    }
}

#[cfg(unix)]
fn send_sigterm_if_other_process(pid: u32) {
    if pid != std::process::id() {
        // SAFETY: sends SIGTERM only to the recorded daemon child process.
        unsafe {
            let _ = libc::kill(pid as libc::pid_t, libc::SIGTERM);
        }
    }
}

#[cfg(not(unix))]
fn send_sigterm_if_other_process(_pid: u32) {}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wait_for_daemon_exit_succeeds_when_new_daemon_replaces_stopped_pid() {
        let temp = tempfile::tempdir().expect("tempdir");
        let grafr_dir = temp.path().join(".grafr");
        fs::create_dir_all(&grafr_dir).expect("create .grafr");
        let lock_path = grafr_dir.join("daemon.lock");

        let dead_pid = (999_999_000u32..999_999_999u32)
            .find(|&pid| pid != std::process::id() && !is_pid_running(pid))
            .expect("find dead PID");

        let mut lock_file = fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(true)
            .open(&lock_path)
            .expect("open daemon.lock");
        lock_file.try_lock().expect("acquire daemon.lock");
        write!(lock_file, "pid={}\nstate=running\n", std::process::id())
            .expect("write lock metadata");
        lock_file.flush().expect("flush lock metadata");

        let client = DaemonClient::for_worktree(temp.path());
        let meta = DaemonMetadata {
            pid: std::process::id(),
            port: 7878,
            socket: client.socket_path(),
            token: "replacement-token".to_string(),
        };
        fs::write(
            client.metadata_path(),
            serde_json::to_vec(&meta).expect("serialize metadata"),
        )
        .expect("write daemon.json");

        let started = Instant::now();
        let res = client.wait_for_daemon_exit(
            &lock_path,
            Some(dead_pid),
            Instant::now() + Duration::from_secs(2),
        );
        assert!(res.is_ok(), "expected Ok when replaced by new PID: {res:?}");
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "expected prompt exit when replacement PID owns daemon.lock"
        );
    }
}
