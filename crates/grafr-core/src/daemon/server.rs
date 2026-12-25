//! Auto-spawned per-worktree background daemon owning `.grafr/db/`, `.grafr/daemon.sock`,
//! `0600` `.grafr/daemon.json`, loopback `127.0.0.1:<port>` listener, and inactivity shutdown.

use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use axum::{
    Json, Router,
    extract::{Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use grafr_kernel::http_guard::{
    constant_time_token_eq, cookie_header_has_valid_session, extract_bearer_token,
    is_allowed_loopback_host_headers, is_allowed_loopback_origin_headers,
    is_unauthenticated_bootstrap_route as is_kernel_unauthenticated_bootstrap_route,
};
use notify::RecursiveMode;
use notify_debouncer_mini::{DebouncedEvent, DebouncedEventBatch, Debouncer, new_debouncer};
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
#[cfg(unix)]
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{Notify, broadcast, mpsc, oneshot, watch};

use crate::adapters::BoxFuture;
use crate::config::{ConfigError, GrafrConfig};
use crate::daemon::protocol::{
    CachedVerificationSummary, ControlPlaneEvent, DaemonMetadata, DaemonStatusReport, IndexSummary,
    IpcEnvelope, IpcPayload, IpcRequest, IpcResponse, default_ipc_endpoint,
};
use crate::store::{GrafrStore, StoreError};

/// Cookie name storing the per-worktree daemon session token for browser studio sessions.
pub const SESSION_COOKIE_NAME: &str = "grafr_session";

/// Pluggable worktree structural indexer invoked by the per-worktree daemon on startup and re-index.
pub trait WorktreeIndexer: Send + Sync {
    fn index_worktree(
        &self,
        worktree_root: &Path,
        store: &GrafrStore,
    ) -> Result<IndexSummary, String>;
}

#[derive(Debug, Error)]
pub enum DaemonServerError {
    #[error("I/O error in worktree daemon: {0}")]
    Io(#[from] std::io::Error),

    #[error(transparent)]
    Config(#[from] ConfigError),

    #[error(transparent)]
    Store(#[from] StoreError),

    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),
}

const INITIAL_SPAWN_GRACE: Duration = Duration::from_secs(2);

struct ActivityTracker {
    active_sessions: AtomicUsize,
    has_served_session: AtomicBool,
    last_activity: Mutex<Instant>,
    idle_timeout: Mutex<Duration>,
    idle_disabled: bool,
    wakeup: Notify,
}

impl ActivityTracker {
    fn new(initial_idle_timeout: Duration, idle_disabled: bool) -> Self {
        Self {
            active_sessions: AtomicUsize::new(0),
            has_served_session: AtomicBool::new(false),
            last_activity: Mutex::new(Instant::now()),
            idle_timeout: Mutex::new(initial_idle_timeout),
            idle_disabled,
            wakeup: Notify::new(),
        }
    }

    fn enter_session(self: &Arc<Self>) -> SessionGuard {
        self.has_served_session.store(true, Ordering::SeqCst);
        self.active_sessions.fetch_add(1, Ordering::SeqCst);
        *self.last_activity.lock().expect("lock last_activity") = Instant::now();
        SessionGuard {
            tracker: Arc::clone(self),
        }
    }

    fn touch(&self) {
        *self.last_activity.lock().expect("lock last_activity") = Instant::now();
    }

    fn update_idle_timeout_without_touch(&self, updated: Duration) {
        *self.idle_timeout.lock().expect("lock idle_timeout") = updated;
        self.wakeup.notify_waiters();
    }

    fn idle_remaining(&self) -> Option<Duration> {
        if self.idle_disabled {
            return Some(Duration::from_secs(86_400));
        }
        let configured = *self.idle_timeout.lock().expect("lock idle_timeout");
        let effective = if self.has_served_session.load(Ordering::SeqCst) {
            configured
        } else {
            configured.max(INITIAL_SPAWN_GRACE)
        };

        if self.active_sessions.load(Ordering::SeqCst) > 0 {
            return Some(effective);
        }
        let elapsed = self
            .last_activity
            .lock()
            .expect("lock last_activity")
            .elapsed();
        if elapsed >= effective {
            None
        } else {
            Some(effective - elapsed)
        }
    }
}

struct SessionGuard {
    tracker: Arc<ActivityTracker>,
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        *self
            .tracker
            .last_activity
            .lock()
            .expect("lock last_activity") = Instant::now();
        self.tracker.active_sessions.fetch_sub(1, Ordering::SeqCst);
        self.tracker.wakeup.notify_waiters();
    }
}

/// Active session guard holding the per-worktree daemon alive while an IPC, MCP, or HTTP
/// request/session is in flight.
pub struct DaemonSessionGuard {
    _inner: SessionGuard,
}

pub type BoxedAsyncRead = Box<dyn AsyncRead + Unpin + Send>;
pub type BoxedAsyncWrite = Box<dyn AsyncWrite + Unpin + Send>;
pub type HttpRouterFactory = Arc<dyn Fn(DaemonHandle) -> Router + Send + Sync>;
pub type McpStdioHandler = Arc<
    dyn Fn(DaemonHandle, BoxedAsyncRead, BoxedAsyncWrite) -> BoxFuture<'static, ()> + Send + Sync,
>;

/// Extension hooks allowing higher-level crates (`grafr-mcp`, `grafr-cli`) to mount `/mcp`
/// Streamable HTTP, `/api/v1` REST routes, and `stdio` MCP stream handlers onto the daemon.
pub struct DaemonServerOptions {
    pub indexer: Arc<dyn WorktreeIndexer>,
    pub http_router_factory: Option<HttpRouterFactory>,
    pub mcp_stdio_handler: Option<McpStdioHandler>,
}

struct SharedDaemonState {
    worktree_root: PathBuf,
    socket_path: PathBuf,
    pid: u32,
    port: u16,
    token: String,
    started_at: Instant,
    store: RwLock<Option<GrafrStore>>,
    indexer: Arc<dyn WorktreeIndexer>,
    mcp_stdio_handler: Option<McpStdioHandler>,
    needs_initial_index: AtomicBool,
    activity: Arc<ActivityTracker>,
    shutdown_tx: watch::Sender<bool>,
    events_tx: broadcast::Sender<ControlPlaneEvent>,
    event_seq: AtomicU64,
    cached_verification: Mutex<CachedVerificationSummary>,
    verification_generation: AtomicU64,
    watcher_running: AtomicBool,
    watcher_dirty: AtomicBool,
    watcher_pending_paths: Mutex<BTreeSet<PathBuf>>,
}

/// Thread-safe handle to the running per-worktree daemon state shared with MCP and HTTP handlers.
#[derive(Clone)]
pub struct DaemonHandle {
    state: Arc<SharedDaemonState>,
}

impl DaemonHandle {
    pub fn worktree_root(&self) -> &Path {
        &self.state.worktree_root
    }

    pub fn socket_path(&self) -> &Path {
        &self.state.socket_path
    }

    pub fn pid(&self) -> u32 {
        self.state.pid
    }

    pub fn port(&self) -> u16 {
        self.state.port
    }

    pub fn token(&self) -> &str {
        &self.state.token
    }

    pub fn verify_token(&self, candidate: &str) -> bool {
        constant_time_token_eq(candidate, &self.state.token)
    }

    pub fn enter_activity_session(&self) -> DaemonSessionGuard {
        DaemonSessionGuard {
            _inner: self.state.activity.enter_session(),
        }
    }

    pub fn touch_activity(&self) {
        self.state.activity.touch();
    }

    pub fn indexer(&self) -> &Arc<dyn WorktreeIndexer> {
        &self.state.indexer
    }

    pub fn subscribe_events(&self) -> broadcast::Receiver<ControlPlaneEvent> {
        self.state.events_tx.subscribe()
    }

    pub fn subscribe_shutdown(&self) -> watch::Receiver<bool> {
        self.state.shutdown_tx.subscribe()
    }

    pub fn broadcast_event(
        &self,
        event: impl Into<String>,
        payload: serde_json::Value,
    ) -> ControlPlaneEvent {
        emit_daemon_event(&self.state, event.into(), payload)
    }

    pub fn cached_verification(&self) -> CachedVerificationSummary {
        self.state
            .cached_verification
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub fn set_cached_verification(&self, summary: CachedVerificationSummary) {
        *self
            .state
            .cached_verification
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = summary;
        self.state
            .verification_generation
            .fetch_add(1, Ordering::SeqCst);
    }

    /// Returns the monotonic counter incremented every time `set_cached_verification` runs.
    pub fn verification_generation(&self) -> u64 {
        self.state.verification_generation.load(Ordering::SeqCst)
    }

    /// Acquires shared in-process read access to the daemon's `GrafrStore`, dropping the read
    /// guard and upgrading to a write lock only when initial indexing or canonical graph reload
    /// is required, using a caller-specified error type `E`.
    pub fn with_store_read_typed<R, E>(
        &self,
        ensure_indexed: bool,
        map_daemon_err: impl FnOnce(String) -> E,
        f: impl FnOnce(&GrafrStore) -> Result<R, E>,
    ) -> Result<R, E> {
        self.state.activity.touch();
        match with_state_store_read_typed(&self.state, ensure_indexed, f) {
            Ok(val) => Ok(val),
            Err(StoreReadErr::ShuttingDown) => {
                Err(map_daemon_err("daemon is shutting down".to_string()))
            }
            Err(StoreReadErr::Sync(msg)) => Err(map_daemon_err(msg)),
            Err(StoreReadErr::Inner(err)) => Err(err),
        }
    }

    /// Acquires shared in-process read access to the daemon's `GrafrStore`, optionally running
    /// initial/branch-reload indexing under a write lock first.
    pub fn with_store_read<R>(
        &self,
        ensure_indexed: bool,
        f: impl FnOnce(&GrafrStore) -> Result<R, String>,
    ) -> Result<R, String> {
        self.with_store_read_typed(ensure_indexed, |err| err, f)
    }

    /// Acquires exclusive in-process access to the daemon's `GrafrStore`, optionally running
    /// initial/branch-reload indexing first, using a caller-specified error type `E`.
    pub fn with_store_typed<R, E>(
        &self,
        ensure_indexed: bool,
        map_daemon_err: impl FnOnce(String) -> E,
        f: impl FnOnce(&GrafrStore) -> Result<R, E>,
    ) -> Result<R, E> {
        self.state.activity.touch();
        let guard = self.state.store.write().unwrap_or_else(|p| p.into_inner());
        let Some(store) = guard.as_ref() else {
            return Err(map_daemon_err("daemon is shutting down".to_string()));
        };
        if ensure_indexed {
            ensure_initial_index(&self.state, store).map_err(map_daemon_err)?;
        } else if store.canonical_files_changed_on_disk() {
            store
                .reload_canonical_graphs()
                .map_err(|err| map_daemon_err(err.to_string()))?;
        }
        f(store)
    }

    /// Acquires exclusive in-process access to the daemon's `GrafrStore`, optionally running
    /// initial/branch-reload indexing first.
    pub fn with_store<R>(
        &self,
        ensure_indexed: bool,
        f: impl FnOnce(&GrafrStore) -> Result<R, String>,
    ) -> Result<R, String> {
        self.with_store_typed(ensure_indexed, |err| err, f)
    }
}

enum StoreReadErr<E> {
    ShuttingDown,
    Sync(String),
    Inner(E),
}

fn with_state_store_read_typed<R, E>(
    state: &SharedDaemonState,
    ensure_indexed: bool,
    f: impl FnOnce(&GrafrStore) -> Result<R, E>,
) -> Result<R, StoreReadErr<E>> {
    for _ in 0..2 {
        {
            let guard = state.store.read().unwrap_or_else(|p| p.into_inner());
            let Some(store) = guard.as_ref() else {
                return Err(StoreReadErr::ShuttingDown);
            };
            let needs_sync = (ensure_indexed && state.needs_initial_index.load(Ordering::SeqCst))
                || store.canonical_files_changed_on_disk();
            if !needs_sync {
                return f(store).map_err(StoreReadErr::Inner);
            }
        }
        // Drop read guard before acquiring write lock to avoid deadlock.
        let guard = state.store.write().unwrap_or_else(|p| p.into_inner());
        let Some(store) = guard.as_ref() else {
            return Err(StoreReadErr::ShuttingDown);
        };
        if ensure_indexed {
            ensure_initial_index(state, store).map_err(StoreReadErr::Sync)?;
        } else if store.canonical_files_changed_on_disk() {
            store
                .reload_canonical_graphs()
                .map_err(|err| StoreReadErr::Sync(err.to_string()))?;
        }
        // Drop write guard before re-acquiring read lock on the next iteration.
    }

    let guard = state.store.write().unwrap_or_else(|p| p.into_inner());
    let Some(store) = guard.as_ref() else {
        return Err(StoreReadErr::ShuttingDown);
    };
    if ensure_indexed {
        ensure_initial_index(state, store).map_err(StoreReadErr::Sync)?;
    } else if store.canonical_files_changed_on_disk() {
        store
            .reload_canonical_graphs()
            .map_err(|err| StoreReadErr::Sync(err.to_string()))?;
    }
    f(store).map_err(StoreReadErr::Inner)
}

fn emit_daemon_event(
    state: &SharedDaemonState,
    event: String,
    payload: serde_json::Value,
) -> ControlPlaneEvent {
    let sequence = state.event_seq.fetch_add(1, Ordering::SeqCst) + 1;
    let msg = ControlPlaneEvent {
        event,
        sequence,
        payload,
    };
    let _ = state.events_tx.send(msg.clone());
    msg
}

fn emit_index_lifecycle_events(state: &SharedDaemonState, summary: &IndexSummary) {
    let summary_json = serde_json::to_value(summary).unwrap_or_else(|_| serde_json::json!({}));
    emit_daemon_event(state, "index_updated".to_string(), summary_json);

    if !summary.relocated_entities.is_empty() {
        emit_daemon_event(
            state,
            "bindings_relocated".to_string(),
            serde_json::json!({
                "relocated_entities": summary.relocated_entities,
                "rewritten_bindings": summary.rewritten_bindings,
            }),
        );
    }

    if !summary.newly_drifted_bindings.is_empty() || !summary.restored_bindings.is_empty() {
        emit_daemon_event(
            state,
            "drift_detected".to_string(),
            serde_json::json!({
                "drifted_bindings": summary.drifted_bindings,
                "newly_drifted_bindings": summary.newly_drifted_bindings,
                "restored_bindings": summary.restored_bindings,
            }),
        );
    }
}

/// Runs the per-worktree daemon with custom indexer, HTTP router (`/mcp`, `/api/v1`), and
/// `stdio` MCP stream handler.
pub async fn run_worktree_daemon_with_options(
    worktree_root: &Path,
    options: DaemonServerOptions,
) -> Result<(), DaemonServerError> {
    run_worktree_daemon_inner(worktree_root, options, false).await
}

/// Runs the per-worktree daemon in foreground mode (`grafr serve --foreground`), disabling
/// the inactivity idle timeout and handling Ctrl-C cleanly inside the daemon event loop so
/// `.grafr/daemon.sock` and `.grafr/daemon.json` are removed during graceful teardown.
pub async fn run_worktree_daemon_foreground(
    worktree_root: &Path,
    options: DaemonServerOptions,
) -> Result<(), DaemonServerError> {
    run_worktree_daemon_inner(worktree_root, options, true).await
}

async fn run_worktree_daemon_inner(
    worktree_root: &Path,
    options: DaemonServerOptions,
    foreground: bool,
) -> Result<(), DaemonServerError> {
    let DaemonServerOptions {
        indexer,
        http_router_factory,
        mcp_stdio_handler,
    } = options;
    let canonical_root =
        fs::canonicalize(worktree_root).unwrap_or_else(|_| worktree_root.to_path_buf());
    let grafr_dir = canonical_root.join(".grafr");
    fs::create_dir_all(&grafr_dir)?;

    // 1. Acquire exclusive per-worktree OS advisory lock before opening RocksDB or sockets.
    let lock_path = grafr_dir.join("daemon.lock");
    let mut lock_file = open_0600_lock_file(&lock_path)?;
    match lock_file.try_lock() {
        Ok(()) => {
            write_lock_metadata(&mut lock_file, std::process::id(), "starting");
        }
        Err(std::fs::TryLockError::WouldBlock) => {
            // Another daemon won the startup race for this worktree.
            return Ok(());
        }
        Err(std::fs::TryLockError::Error(io_err)) => return Err(DaemonServerError::Io(io_err)),
    }

    // Non-fatally wire local `merge.grafr-rdf.driver` on fresh teammate clones running `grafr verify` or `grafr serve`.
    let _ = crate::scaffold::ensure_git_merge_driver_configured(&canonical_root);

    // 2. Load `.grafr/config.toml` (falling back to defaults if absent).
    let config_path = grafr_dir.join("config.toml");
    let config = if config_path.is_file() {
        GrafrConfig::load(&config_path)?
    } else {
        GrafrConfig::default()
    };
    let preferred_port = config.daemon.effective_preferred_port();
    let idle_timeout = config.daemon.effective_idle_timeout();

    // 3. Exclusively open the worktree's RocksDB-backed Oxigraph cache.
    let store = GrafrStore::open_worktree(&canonical_root)?;

    // 4. Bind `127.0.0.1:<preferred_port>`, probing sequentially `preferred_port + 1 ..= + 64` before OS port `0`.
    let tcp_listener = bind_loopback_tcp_listener(preferred_port).await?;
    let bound_port = tcp_listener.local_addr()?.port();

    // 5. Bind per-worktree local IPC endpoint (Unix socket `.grafr/daemon.sock` with `0600`
    // permissions, or per-worktree Named Pipe on Windows).
    let socket_path = default_ipc_endpoint(&canonical_root, &grafr_dir);
    let mut ipc_listener = bind_ipc_listener(&canonical_root, &socket_path)?;

    // 6. Generate 256-bit cryptographic session token and atomically publish `0600` `.grafr/daemon.json`.
    let token = generate_cryptographic_token()?;
    let pid = std::process::id();
    let metadata = DaemonMetadata {
        pid,
        port: bound_port,
        socket: socket_path.clone(),
        token: token.clone(),
    };
    let daemon_json_path = grafr_dir.join("daemon.json");
    write_0600_daemon_json(&daemon_json_path, &metadata)?;
    write_lock_metadata(&mut lock_file, pid, "running");

    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
    let (events_tx, _) = broadcast::channel(256);
    let activity = Arc::new(ActivityTracker::new(idle_timeout, foreground));
    let (_fs_watcher, mut watch_rx) =
        start_worktree_watcher(&canonical_root, &config.project.exclude);
    let state = Arc::new(SharedDaemonState {
        worktree_root: canonical_root,
        socket_path: socket_path.clone(),
        pid,
        port: bound_port,
        token,
        started_at: Instant::now(),
        store: RwLock::new(Some(store)),
        indexer,
        mcp_stdio_handler,
        needs_initial_index: AtomicBool::new(true),
        activity: Arc::clone(&activity),
        shutdown_tx,
        events_tx,
        event_seq: AtomicU64::new(0),
        cached_verification: Mutex::new(CachedVerificationSummary::default()),
        verification_generation: AtomicU64::new(0),
        watcher_running: AtomicBool::new(false),
        watcher_dirty: AtomicBool::new(false),
        watcher_pending_paths: Mutex::new(BTreeSet::new()),
    });

    let daemon_handle = DaemonHandle {
        state: Arc::clone(&state),
    };
    let app = build_loopback_http_router(daemon_handle, http_router_factory);
    let (http_stop_tx, http_stop_rx) = oneshot::channel::<()>();
    let mut http_server_task = tokio::spawn(async move {
        let _ = axum::serve(tcp_listener, app)
            .with_graceful_shutdown(async move {
                let _ = http_stop_rx.await;
            })
            .await;
    });

    let ctrl_c_fut = async {
        if foreground {
            let _ = tokio::signal::ctrl_c().await;
        } else {
            std::future::pending::<()>().await;
        }
    };
    tokio::pin!(ctrl_c_fut);

    #[cfg(unix)]
    let mut sigterm =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
    let sigterm_fut = async {
        #[cfg(unix)]
        {
            if let Some(ref mut sig) = sigterm {
                let _ = sig.recv().await;
            } else {
                std::future::pending::<()>().await;
            }
        }
        #[cfg(not(unix))]
        {
            std::future::pending::<()>().await;
        }
    };
    tokio::pin!(sigterm_fut);

    // 7. Accept IPC clients, debounced filesystem/Git events, shutdown notifications,
    // and idle expiration while `axum` serves loopback HTTP (`/health`, `/mcp`, `/api/v1`).
    // Note: filesystem watcher notifications intentionally do NOT enter or touch `activity`,
    // so an active watcher alone never blocks automatic idle daemon shutdown.
    let mut active_tasks = tokio::task::JoinSet::new();
    while let Some(rem) = activity.idle_remaining() {
        let sleep_dur = rem.max(Duration::from_millis(5));

        tokio::select! {
            biased;

            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }

            _ = &mut sigterm_fut => {
                let _ = state.shutdown_tx.send(true);
                break;
            }

            _ = &mut ctrl_c_fut, if foreground => {
                let _ = state.shutdown_tx.send(true);
                break;
            }

            accept_res = accept_ipc_connection(&mut ipc_listener) => {
                if let Ok(stream) = accept_res {
                    let st = Arc::clone(&state);
                    let guard = st.activity.enter_session();
                    active_tasks.spawn(async move {
                        let _guard = guard;
                        let _ = handle_ipc_connection(stream, st).await;
                    });
                }
            }

            Some(mut changed_paths) = recv_watched_paths(&mut watch_rx) => {
                if let Some(rx) = watch_rx.as_mut() {
                    while let Ok(more) = rx.try_recv() {
                        changed_paths.extend(more);
                    }
                }
                schedule_watched_filesystem_batch(&state, changed_paths, &mut active_tasks);
            }

            () = activity.wakeup.notified() => {
                if activity.idle_remaining().is_none() {
                    break;
                }
            }

            () = tokio::time::sleep(sleep_dur), if !foreground => {
                if activity.idle_remaining().is_none() {
                    break;
                }
            }
        }

        while active_tasks.try_join_next().is_some() {}
    }

    drop(_fs_watcher);
    write_lock_metadata(&mut lock_file, pid, "stopping");
    let _ = state.shutdown_tx.send(true);

    // Stop accepting new IPC/HTTP clients and remove socket/metadata immediately while still
    // holding `daemon.lock` so no new client connects to the dying daemon.
    drop(ipc_listener);
    #[cfg(unix)]
    let _ = fs::remove_file(&socket_path);
    let _ = fs::remove_file(&daemon_json_path);

    let _ = http_stop_tx.send(());
    let drain_res = tokio::time::timeout(Duration::from_secs(2), async {
        let _ = (&mut http_server_task).await;
        while active_tasks.join_next().await.is_some() {}
    })
    .await;
    if drain_res.is_err() {
        http_server_task.abort();
        active_tasks.abort_all();
    }

    // Wait for any in-flight `spawn_blocking` store user to finish, flush RocksDB memtables/WAL
    // to SSTs, and drop `GrafrStore` (releasing `.grafr/db/LOCK`) strictly BEFORE dropping
    // `lock_file` (releasing `.grafr/daemon.lock`).
    let close_state = Arc::clone(&state);
    let _ = tokio::task::spawn_blocking(move || {
        let mut guard = close_state.store.write().unwrap_or_else(|p| p.into_inner());
        if let Some(store) = guard.take() {
            let _ = store.flush();
            drop(store);
        }
    })
    .await;

    drop(state);
    drop(lock_file);
    Ok(())
}

async fn handle_ipc_connection<S>(
    stream: S,
    state: Arc<SharedDaemonState>,
) -> Result<(), std::io::Error>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (reader, mut writer) = tokio::io::split(stream);
    let mut buf_reader = BufReader::new(reader);
    let mut line = String::new();

    loop {
        line.clear();
        let n = buf_reader.read_line(&mut line).await?;
        if n == 0 {
            break;
        }
        if line.trim().is_empty() {
            continue;
        }
        state.activity.touch();

        let parsed_env = serde_json::from_str::<IpcEnvelope>(&line);
        if let Ok(ref envelope) = parsed_env
            && constant_time_token_eq(&envelope.token, &state.token)
            && matches!(envelope.request, IpcRequest::McpStdio)
        {
            if let Some(ref handler) = state.mcp_stdio_handler {
                let ack = IpcResponse::Ok {
                    payload: IpcPayload::McpStdioReady,
                };
                let mut encoded = serde_json::to_vec(&ack).expect("serialize McpStdioReady");
                encoded.push(b'\n');
                writer.write_all(&encoded).await?;
                writer.flush().await?;

                let mcp_handler = Arc::clone(handler);
                let handle = DaemonHandle {
                    state: Arc::clone(&state),
                };
                (mcp_handler)(handle, Box::new(buf_reader), Box::new(writer)).await;
                return Ok(());
            } else {
                let err_resp = IpcResponse::Error {
                    code: "unsupported".to_string(),
                    message: "MCP stdio stream handler is not configured on this daemon"
                        .to_string(),
                };
                let mut encoded = serde_json::to_vec(&err_resp).unwrap_or_default();
                encoded.push(b'\n');
                writer.write_all(&encoded).await?;
                writer.flush().await?;
                continue;
            }
        }

        let (response, trigger_shutdown) = match parsed_env {
            Ok(envelope) => {
                if !constant_time_token_eq(&envelope.token, &state.token) {
                    (
                        IpcResponse::Error {
                            code: "unauthorized".to_string(),
                            message: "invalid daemon session token".to_string(),
                        },
                        false,
                    )
                } else if matches!(envelope.request, IpcRequest::Shutdown) {
                    (
                        IpcResponse::Ok {
                            payload: IpcPayload::ShuttingDown,
                        },
                        true,
                    )
                } else {
                    let st = Arc::clone(&state);
                    let req = envelope.request;
                    match tokio::task::spawn_blocking(move || dispatch_ipc_request(&st, req)).await
                    {
                        Ok(res) => res,
                        Err(err) => (
                            IpcResponse::Error {
                                code: "internal".to_string(),
                                message: format!("IPC task failed: {err}"),
                            },
                            false,
                        ),
                    }
                }
            }
            Err(err) => (
                IpcResponse::Error {
                    code: "bad_request".to_string(),
                    message: format!("malformed IPC request JSON: {err}"),
                },
                false,
            ),
        };

        let mut encoded = serde_json::to_vec(&response).unwrap_or_else(|_| {
            b"{\"status\":\"error\",\"code\":\"internal\",\"message\":\"serialization error\"}"
                .to_vec()
        });
        encoded.push(b'\n');
        writer.write_all(&encoded).await?;
        writer.flush().await?;

        if trigger_shutdown {
            let _ = state.shutdown_tx.send(true);
            break;
        }
    }

    Ok(())
}

fn ensure_initial_index(state: &SharedDaemonState, store: &GrafrStore) -> Result<(), String> {
    if store.canonical_files_changed_on_disk() {
        store
            .reload_canonical_graphs()
            .map_err(|err| err.to_string())?;
        reset_local_branch_digest_cache(&state.worktree_root, store);
        state.needs_initial_index.store(false, Ordering::SeqCst);
        if let Err(err) = state.indexer.index_worktree(&state.worktree_root, store) {
            state.needs_initial_index.store(true, Ordering::SeqCst);
            return Err(err);
        }
        return Ok(());
    }

    if state.needs_initial_index.swap(false, Ordering::SeqCst)
        && let Err(err) = state.indexer.index_worktree(&state.worktree_root, store)
    {
        state.needs_initial_index.store(true, Ordering::SeqCst);
        return Err(err);
    }
    Ok(())
}

fn reload_daemon_config(state: &SharedDaemonState) -> Result<(), ConfigError> {
    let config_path = state.worktree_root.join(".grafr/config.toml");
    if config_path.is_file() {
        let cfg = GrafrConfig::load(&config_path)?;
        state
            .activity
            .update_idle_timeout_without_touch(cfg.daemon.effective_idle_timeout());
    }
    Ok(())
}

fn reset_local_branch_digest_cache(worktree_root: &Path, store: &GrafrStore) {
    let _ = fs::remove_file(worktree_root.join(".grafr/db/entity_digests.json"));
    let _ = store.bulk_replace_actual_graph(&[]);
}

async fn recv_watched_paths(
    watch_rx: &mut Option<mpsc::UnboundedReceiver<Vec<PathBuf>>>,
) -> Option<Vec<PathBuf>> {
    match watch_rx.as_mut() {
        Some(rx) => rx.recv().await,
        None => std::future::pending().await,
    }
}

fn start_worktree_watcher(
    worktree_root: &Path,
    exclude_dirs: &[String],
) -> (
    Option<Debouncer<notify::RecommendedWatcher>>,
    Option<mpsc::UnboundedReceiver<Vec<PathBuf>>>,
) {
    let root = worktree_root.to_path_buf();
    let excludes: BTreeSet<String> = exclude_dirs.iter().cloned().collect();
    let (tx, rx) = mpsc::unbounded_channel::<Vec<PathBuf>>();

    let mut debouncer = match new_debouncer(
        Duration::from_millis(75),
        move |res: notify_debouncer_mini::DebounceEventResult| {
            let Ok(batch) = res else {
                return;
            };
            let relevant: Vec<PathBuf> = match batch {
                DebouncedEventBatch::Events(events) => events
                    .into_iter()
                    .filter_map(|ev: DebouncedEvent| {
                        is_relevant_watched_path(&root, &ev.path, &excludes).then_some(ev.path)
                    })
                    .collect(),
                DebouncedEventBatch::Rescan => vec![root.join("__grafr_rescan__")],
                _ => Vec::new(),
            };
            if !relevant.is_empty() {
                let _ = tx.send(relevant);
            }
        },
    ) {
        Ok(d) => d,
        Err(_) => return (None, None),
    };

    if debouncer
        .watcher()
        .watch(worktree_root, RecursiveMode::Recursive)
        .is_err()
    {
        return (None, None);
    }

    (Some(debouncer), Some(rx))
}

fn is_relevant_watched_path(
    worktree_root: &Path,
    path: &Path,
    excludes: &BTreeSet<String>,
) -> bool {
    let Ok(rel) = path.strip_prefix(worktree_root) else {
        return false;
    };
    let mut comps = rel.components();
    let Some(Component::Normal(first_os)) = comps.next() else {
        return false;
    };
    let first = first_os.to_string_lossy();

    if first == ".git" || excludes.contains(first.as_ref()) {
        return false;
    }

    if let Some(fname) = path.file_name().and_then(|n| n.to_str())
        && fname.starts_with(".tmp")
    {
        return false;
    }

    if first == ".grafr" {
        let Some(Component::Normal(second_os)) = comps.next() else {
            return false;
        };
        let second = second_os.to_string_lossy();
        return matches!(
            second.as_ref(),
            "ontology.ttl"
                | "vocabulary.ttl"
                | "desired.trig"
                | "config.toml"
                | "semantic"
                | "shapes"
                | "queries"
        );
    }

    true
}

async fn bind_loopback_tcp_listener(preferred_port: u16) -> Result<TcpListener, std::io::Error> {
    for offset in 0..=64u16 {
        let Some(candidate) = preferred_port.checked_add(offset) else {
            break;
        };
        if candidate == 0 {
            continue;
        }
        if let Ok(listener) = TcpListener::bind(("127.0.0.1", candidate)).await {
            return Ok(listener);
        }
    }
    TcpListener::bind(("127.0.0.1", 0)).await
}

fn schedule_watched_filesystem_batch(
    state: &Arc<SharedDaemonState>,
    changed_paths: Vec<PathBuf>,
    active_tasks: &mut tokio::task::JoinSet<()>,
) {
    if changed_paths.is_empty() {
        return;
    }
    {
        let mut pending = state
            .watcher_pending_paths
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        pending.extend(changed_paths);
    }
    state.watcher_dirty.store(true, Ordering::SeqCst);

    if state
        .watcher_running
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
    {
        let st = Arc::clone(state);
        active_tasks.spawn(async move {
            let _ = tokio::task::spawn_blocking(move || run_coalesced_watcher_batches(st)).await;
        });
    }
}

struct WatcherRunningGuard<'a>(&'a AtomicBool);

impl Drop for WatcherRunningGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

fn run_coalesced_watcher_batches(state: Arc<SharedDaemonState>) {
    let mut running_guard = Some(WatcherRunningGuard(&state.watcher_running));
    loop {
        if *state.shutdown_tx.borrow() {
            break;
        }
        state.watcher_dirty.store(false, Ordering::SeqCst);
        let batch: Vec<PathBuf> = {
            let mut pending = state
                .watcher_pending_paths
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            std::mem::take(&mut *pending).into_iter().collect()
        };
        if !batch.is_empty() {
            handle_watched_filesystem_batch(&state, &batch);
        }
        if !state.watcher_dirty.load(Ordering::SeqCst) {
            drop(running_guard.take());
            if !state.watcher_dirty.load(Ordering::SeqCst) || *state.shutdown_tx.borrow() {
                break;
            }
            if state
                .watcher_running
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
            {
                break;
            }
            running_guard = Some(WatcherRunningGuard(&state.watcher_running));
        }
    }
}

fn handle_watched_filesystem_batch(state: &SharedDaemonState, changed_paths: &[PathBuf]) {
    let mut touches_config = false;
    let mut touches_source_or_queries = false;

    for path in changed_paths {
        let Ok(rel) = path.strip_prefix(&state.worktree_root) else {
            continue;
        };
        if rel == Path::new(".grafr/config.toml") {
            touches_config = true;
        } else if !rel.starts_with(".grafr") || rel.starts_with(".grafr/queries") {
            touches_source_or_queries = true;
        }
    }

    if touches_config {
        let _ = reload_daemon_config(state);
    }

    // Avoid racing pre-emptive background indexing against an incoming cold `grafr init` / `grafr index`
    // IPC request before the daemon has served its initial index pass.
    if state.needs_initial_index.load(Ordering::SeqCst) {
        return;
    }

    let guard = state.store.write().unwrap_or_else(|p| p.into_inner());
    let Some(store) = guard.as_ref() else {
        return;
    };
    let canonical_changed = store.canonical_files_changed_on_disk();
    if !canonical_changed && !touches_source_or_queries {
        return;
    }

    if canonical_changed {
        if store.reload_canonical_graphs().is_err() {
            return;
        }
        reset_local_branch_digest_cache(&state.worktree_root, store);
    }

    state.needs_initial_index.store(false, Ordering::SeqCst);
    if let Ok(summary) = state.indexer.index_worktree(&state.worktree_root, store) {
        drop(guard);
        emit_index_lifecycle_events(state, &summary);
    }
}

fn shutting_down_ipc_response() -> IpcResponse {
    IpcResponse::Error {
        code: "shutting_down".to_string(),
        message: "daemon is shutting down".to_string(),
    }
}

fn dispatch_ipc_request(state: &SharedDaemonState, request: IpcRequest) -> (IpcResponse, bool) {
    match request {
        IpcRequest::Status => {
            match with_state_store_read_typed(state, false, |store| store.quad_counts()) {
                Ok(counts) => (
                    IpcResponse::Ok {
                        payload: IpcPayload::DaemonStatus(DaemonStatusReport {
                            running: true,
                            worktree: state.worktree_root.clone(),
                            pid: Some(state.pid),
                            port: Some(state.port),
                            socket: state.socket_path.clone(),
                            uptime_ms: Some(state.started_at.elapsed().as_millis() as u64),
                            graphs: Some(counts),
                        }),
                    },
                    false,
                ),
                Err(StoreReadErr::ShuttingDown) => (shutting_down_ipc_response(), false),
                Err(StoreReadErr::Sync(message)) => (
                    IpcResponse::Error {
                        code: "reload_failed".to_string(),
                        message,
                    },
                    false,
                ),
                Err(StoreReadErr::Inner(err)) => (
                    IpcResponse::Error {
                        code: "store_error".to_string(),
                        message: err.to_string(),
                    },
                    false,
                ),
            }
        }
        IpcRequest::ReloadCanonical => {
            if let Err(err) = reload_daemon_config(state) {
                return (
                    IpcResponse::Error {
                        code: "config_error".to_string(),
                        message: err.to_string(),
                    },
                    false,
                );
            }
            let guard = state.store.write().unwrap_or_else(|p| p.into_inner());
            let Some(store) = guard.as_ref() else {
                return (shutting_down_ipc_response(), false);
            };
            match store.reload_canonical_graphs() {
                Ok(graphs) => {
                    drop(guard);
                    emit_daemon_event(
                        state,
                        "graph_updated".to_string(),
                        serde_json::json!({ "graphs": graphs }),
                    );
                    (
                        IpcResponse::Ok {
                            payload: IpcPayload::GraphsReloaded { graphs },
                        },
                        false,
                    )
                }
                Err(err) => (
                    IpcResponse::Error {
                        code: "reload_failed".to_string(),
                        message: err.to_string(),
                    },
                    false,
                ),
            }
        }
        IpcRequest::IndexWorktree => {
            if let Err(err) = reload_daemon_config(state) {
                return (
                    IpcResponse::Error {
                        code: "config_error".to_string(),
                        message: err.to_string(),
                    },
                    false,
                );
            }
            let guard = state.store.write().unwrap_or_else(|p| p.into_inner());
            let Some(store) = guard.as_ref() else {
                return (shutting_down_ipc_response(), false);
            };
            if let Err(err) = store.reload_canonical_graphs() {
                return (
                    IpcResponse::Error {
                        code: "reload_failed".to_string(),
                        message: err.to_string(),
                    },
                    false,
                );
            }
            state.needs_initial_index.store(false, Ordering::SeqCst);
            match state.indexer.index_worktree(&state.worktree_root, store) {
                Ok(summary) => {
                    drop(guard);
                    emit_index_lifecycle_events(state, &summary);
                    (
                        IpcResponse::Ok {
                            payload: IpcPayload::WorktreeIndexed(summary),
                        },
                        false,
                    )
                }
                Err(err) => (
                    IpcResponse::Error {
                        code: "index_failed".to_string(),
                        message: err,
                    },
                    false,
                ),
            }
        }
        IpcRequest::QuerySparql { query, format } => {
            match with_state_store_read_typed(state, true, |store| {
                store.execute_query(&query, format)
            }) {
                Ok(output) => (
                    IpcResponse::Ok {
                        payload: IpcPayload::QueryOutput { output },
                    },
                    false,
                ),
                Err(StoreReadErr::ShuttingDown) => (shutting_down_ipc_response(), false),
                Err(StoreReadErr::Sync(message)) => (
                    IpcResponse::Error {
                        code: "index_failed".to_string(),
                        message,
                    },
                    false,
                ),
                Err(StoreReadErr::Inner(err)) => (
                    IpcResponse::Error {
                        code: "query_failed".to_string(),
                        message: err.to_string(),
                    },
                    false,
                ),
            }
        }
        IpcRequest::UpdateSparql { update } => {
            let guard = state.store.write().unwrap_or_else(|p| p.into_inner());
            let Some(store) = guard.as_ref() else {
                return (shutting_down_ipc_response(), false);
            };
            if let Err(err) = ensure_initial_index(state, store) {
                return (
                    IpcResponse::Error {
                        code: "index_failed".to_string(),
                        message: err,
                    },
                    false,
                );
            }
            match store.execute_confirmed_update(&update) {
                Ok(graphs) => {
                    drop(guard);
                    emit_daemon_event(
                        state,
                        "graph_updated".to_string(),
                        serde_json::json!({ "graphs": graphs }),
                    );
                    (
                        IpcResponse::Ok {
                            payload: IpcPayload::UpdateApplied { graphs },
                        },
                        false,
                    )
                }
                Err(err) => (
                    IpcResponse::Error {
                        code: "update_failed".to_string(),
                        message: err.to_string(),
                    },
                    false,
                ),
            }
        }
        IpcRequest::McpStdio => (
            IpcResponse::Error {
                code: "unsupported".to_string(),
                message: "McpStdio must be handled at connection upgrade layer".to_string(),
            },
            false,
        ),
        IpcRequest::Shutdown => (
            IpcResponse::Ok {
                payload: IpcPayload::ShuttingDown,
            },
            true,
        ),
    }
}

pub fn build_loopback_http_router(
    handle: DaemonHandle,
    extra_router_factory: Option<HttpRouterFactory>,
) -> Router {
    let health_handle = handle.clone();
    let health_handler = move || {
        let h = health_handle.clone();
        async move {
            Json(serde_json::json!({
                "status": "ok",
                "pid": h.pid(),
                "port": h.port(),
            }))
        }
    };

    let router = match extra_router_factory {
        Some(factory) => Router::new()
            .route("/health", get(health_handler))
            .merge(factory(handle.clone())),
        None => Router::new()
            .route("/", get(health_handler.clone()))
            .route("/health", get(health_handler)),
    };

    router.layer(middleware::from_fn_with_state(
        handle,
        loopback_auth_and_activity_middleware,
    ))
}

async fn loopback_auth_and_activity_middleware(
    State(handle): State<DaemonHandle>,
    req: Request,
    next: Next,
) -> Response {
    let _session_guard = handle.enter_activity_session();
    let headers = req.headers();
    let expected_port = handle.port();

    if !is_allowed_loopback_host(headers, expected_port) {
        return forbidden_json_response("forbidden: missing or non-loopback Host header");
    }
    if !is_allowed_loopback_origin(headers, expected_port) {
        return forbidden_json_response("forbidden: cross-origin or null Origin header");
    }

    let method = req.method();
    let path = req.uri().path();
    if is_unauthenticated_bootstrap_route(method.as_str(), path) {
        return next.run(req).await;
    }

    if !is_request_authenticated(&handle, headers) {
        return unauthorized_json_response("unauthorized");
    }

    next.run(req).await
}

fn is_unauthenticated_bootstrap_route(method: &str, path: &str) -> bool {
    is_kernel_unauthenticated_bootstrap_route(method, path)
}

/// Verifies either `Authorization: Bearer <token>` or `Cookie: grafr_session=<token>`
/// in constant time against the daemon's `0600` session token.
pub fn is_request_authenticated(handle: &DaemonHandle, headers: &HeaderMap) -> bool {
    let bearer_ok = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(extract_bearer_token)
        .is_some_and(|token| handle.verify_token(token));
    if bearer_ok {
        return true;
    }

    for cookie_hdr in headers.get_all(header::COOKIE) {
        let Ok(raw_cookies) = cookie_hdr.to_str() else {
            continue;
        };
        if cookie_header_has_valid_session(raw_cookies, SESSION_COOKIE_NAME, handle.token()) {
            return true;
        }
    }

    false
}

fn forbidden_json_response(reason: &str) -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(serde_json::json!({ "error": reason })),
    )
        .into_response()
}

fn unauthorized_json_response(reason: &str) -> Response {
    (
        StatusCode::UNAUTHORIZED,
        [(header::WWW_AUTHENTICATE, "Bearer realm=\"grafr\"")],
        Json(serde_json::json!({ "error": reason })),
    )
        .into_response()
}

fn is_allowed_loopback_host(headers: &HeaderMap, expected_port: u16) -> bool {
    is_allowed_loopback_host_headers(
        headers
            .get_all(header::HOST)
            .iter()
            .map(|v| v.to_str().ok()),
        expected_port,
    )
}

fn is_allowed_loopback_origin(headers: &HeaderMap, expected_port: u16) -> bool {
    #[cfg(debug_assertions)]
    let dev_origin = std::env::var("GRAFR_VITE_DEV_URL").ok();
    #[cfg(not(debug_assertions))]
    let dev_origin: Option<String> = None;

    is_allowed_loopback_origin_headers(
        headers
            .get_all(header::ORIGIN)
            .iter()
            .map(|v| v.to_str().ok()),
        expected_port,
        dev_origin.as_deref(),
    )
}

#[cfg(unix)]
type PlatformIpcListener = UnixListener;

#[cfg(unix)]
type PlatformIpcStream = UnixStream;

#[cfg(windows)]
struct PlatformIpcListener {
    pipe_name: PathBuf,
    current: tokio::net::windows::named_pipe::NamedPipeServer,
}

#[cfg(windows)]
type PlatformIpcStream = tokio::net::windows::named_pipe::NamedPipeServer;

#[cfg(unix)]
fn bind_ipc_listener(
    worktree_root: &Path,
    socket_path: &Path,
) -> Result<PlatformIpcListener, std::io::Error> {
    let _ = fs::remove_file(socket_path);
    let listener = if socket_path.as_os_str().len() < 100 {
        UnixListener::bind(socket_path)?
    } else {
        // Fallback for deeply nested filesystem paths near OS `SUN_LEN` (~104-108 bytes).
        let prev_dir = std::env::current_dir().ok();
        std::env::set_current_dir(worktree_root)?;
        let bind_res = UnixListener::bind(".grafr/daemon.sock");
        if let Some(prev) = prev_dir {
            let _ = std::env::set_current_dir(prev);
        }
        bind_res?
    };
    fs::set_permissions(socket_path, fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

#[cfg(windows)]
fn bind_ipc_listener(
    _worktree_root: &Path,
    pipe_name: &Path,
) -> Result<PlatformIpcListener, std::io::Error> {
    let current = tokio::net::windows::named_pipe::ServerOptions::new()
        .first_pipe_instance(true)
        .create(pipe_name)?;
    Ok(PlatformIpcListener {
        pipe_name: pipe_name.to_path_buf(),
        current,
    })
}

#[cfg(unix)]
async fn accept_ipc_connection(
    listener: &mut PlatformIpcListener,
) -> Result<PlatformIpcStream, std::io::Error> {
    let (stream, _addr) = listener.accept().await?;
    Ok(stream)
}

#[cfg(windows)]
async fn accept_ipc_connection(
    listener: &mut PlatformIpcListener,
) -> Result<PlatformIpcStream, std::io::Error> {
    listener.current.connect().await?;
    let next = tokio::net::windows::named_pipe::ServerOptions::new().create(&listener.pipe_name)?;
    Ok(std::mem::replace(&mut listener.current, next))
}

fn open_0600_lock_file(path: &Path) -> Result<File, std::io::Error> {
    let mut opts = OpenOptions::new();
    opts.create(true).read(true).write(true).truncate(false);
    #[cfg(unix)]
    opts.mode(0o600);
    opts.open(path)
}

fn write_lock_metadata(lock_file: &mut File, pid: u32, state: &str) {
    let _ = lock_file.seek(SeekFrom::Start(0));
    let _ = lock_file.set_len(0);
    let _ = write!(lock_file, "pid={pid}\nstate={state}\n");
    let _ = lock_file.flush();
}

fn write_0600_daemon_json(path: &Path, metadata: &DaemonMetadata) -> Result<(), DaemonServerError> {
    let tmp_path = path.with_extension("json.tmp");
    let _ = fs::remove_file(&tmp_path);
    let mut opts = OpenOptions::new();
    opts.create_new(true).write(true);
    #[cfg(unix)]
    opts.mode(0o600);
    let mut file = opts.open(&tmp_path)?;
    set_0600_permissions(&tmp_path)?;
    let mut encoded = serde_json::to_vec_pretty(metadata)?;
    encoded.push(b'\n');
    file.write_all(&encoded)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&tmp_path, path)?;
    set_0600_permissions(path)?;
    Ok(())
}

#[cfg(unix)]
fn set_0600_permissions(path: &Path) -> Result<(), std::io::Error> {
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
fn set_0600_permissions(_path: &Path) -> Result<(), std::io::Error> {
    Ok(())
}

fn generate_cryptographic_token() -> Result<String, std::io::Error> {
    let mut raw = [0u8; 32];
    getrandom::fill(&mut raw).map_err(|err| std::io::Error::other(err.to_string()))?;
    let mut hex = String::with_capacity(64);
    for b in raw {
        hex.push_str(&format!("{b:02x}"));
    }
    Ok(hex)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Condvar;

    struct NoopIndexer;

    impl WorktreeIndexer for NoopIndexer {
        fn index_worktree(
            &self,
            _worktree_root: &Path,
            _store: &GrafrStore,
        ) -> Result<IndexSummary, String> {
            Ok(IndexSummary::default())
        }
    }

    fn make_test_handle(worktree_root: &Path) -> DaemonHandle {
        let store = GrafrStore::open_worktree(worktree_root).expect("open store");
        let (shutdown_tx, _) = watch::channel(false);
        let (events_tx, _) = broadcast::channel(16);
        let state = Arc::new(SharedDaemonState {
            worktree_root: worktree_root.to_path_buf(),
            socket_path: worktree_root.join(".grafr/daemon.sock"),
            pid: std::process::id(),
            port: 0,
            token: "test-token".to_string(),
            started_at: Instant::now(),
            store: RwLock::new(Some(store)),
            indexer: Arc::new(NoopIndexer),
            mcp_stdio_handler: None,
            needs_initial_index: AtomicBool::new(false),
            activity: Arc::new(ActivityTracker::new(Duration::from_secs(60), true)),
            shutdown_tx,
            events_tx,
            event_seq: AtomicU64::new(0),
            cached_verification: Mutex::new(CachedVerificationSummary::default()),
            verification_generation: AtomicU64::new(0),
            watcher_running: AtomicBool::new(false),
            watcher_dirty: AtomicBool::new(false),
            watcher_pending_paths: Mutex::new(BTreeSet::new()),
        });
        DaemonHandle { state }
    }

    #[test]
    fn with_store_read_allows_concurrent_readers_and_reloads_on_change() {
        let dir = tempfile::tempdir().expect("tempdir");
        let handle = make_test_handle(dir.path());

        let sync_pair = Arc::new((Mutex::new(0usize), Condvar::new()));
        let mut threads = Vec::new();
        for _ in 0..2 {
            let h = handle.clone();
            let pair = Arc::clone(&sync_pair);
            threads.push(std::thread::spawn(move || {
                h.with_store_read(false, |store| {
                    let _ = store.quad_counts().map_err(|err| err.to_string())?;
                    let (lock, cvar) = &*pair;
                    let mut inside = lock.lock().expect("lock inside");
                    *inside += 1;
                    cvar.notify_all();
                    let deadline = Instant::now() + Duration::from_secs(2);
                    while *inside < 2 {
                        let rem = deadline.saturating_duration_since(Instant::now());
                        if rem.is_zero() {
                            return Err("readers did not execute concurrently".to_string());
                        }
                        let (next, _) = cvar.wait_timeout(inside, rem).expect("wait_timeout");
                        inside = next;
                    }
                    Ok(())
                })
            }));
        }
        for t in threads {
            t.join()
                .expect("reader thread panicked")
                .expect("concurrent read failed");
        }

        // Slow path: canonical file change drops read guard, reloads under write guard, and reads.
        let grafr_dir = dir.path().join(".grafr");
        fs::create_dir_all(&grafr_dir).expect("mkdir .grafr");
        fs::write(
            grafr_dir.join("vocabulary.ttl"),
            "@prefix skos: <http://www.w3.org/2004/02/skos/core#> .\n<urn:grafr:concept:billing> a skos:Concept ; skos:prefLabel \"Billing\" .\n",
        )
        .expect("write vocabulary.ttl");

        let vocab_count = handle
            .with_store_read(false, |store| {
                store
                    .count_graph_quads(crate::iri::GraphKind::Vocabulary)
                    .map_err(|err| err.to_string())
            })
            .expect("slow-path reload read");
        assert_eq!(vocab_count, 2);

        // verification_generation increments on each set_cached_verification call.
        assert_eq!(handle.verification_generation(), 0);
        handle.set_cached_verification(CachedVerificationSummary::default());
        assert_eq!(handle.verification_generation(), 1);
        handle.set_cached_verification(CachedVerificationSummary::default());
        assert_eq!(handle.verification_generation(), 2);
    }
}
