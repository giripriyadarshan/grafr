//! Reusable Control-Plane integration test harness for Grafr.
//!
//! Provisions isolated temporary Git repositories and parallel linked Git worktrees
//! on disk, runs the real `grafr` binary over IPC/CLI against real Oxigraph storage,
//! exposes deterministic `FakeLlmProvider` and `InMemorySecretStore` external-world
//! adapters, and deterministically terminates any auto-spawned background daemons on `Drop`.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use grafr_core::adapters::{
    BoxFuture, DomainConceptProposal, EnrichmentRequest, EnrichmentResponse, LlmProvider,
    LlmProviderError, SecretStore, SecretStoreError, SemanticBindingProposal, TokenUsage,
};
use serde::Deserialize;
use tempfile::TempDir;

/// Captured result of invoking a `grafr` or `git` CLI command inside a test worktree.
#[derive(Debug, Clone)]
pub struct CommandOutput {
    pub exit_code: Option<i32>,
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

impl CommandOutput {
    pub fn from_output(output: Output) -> Self {
        Self {
            exit_code: output.status.code(),
            success: output.status.success(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }

    pub fn assert_success(&self) -> &Self {
        assert!(
            self.success,
            "expected command to succeed (exit_code={:?})\n--- stdout ---\n{}\n--- stderr ---\n{}",
            self.exit_code, self.stdout, self.stderr
        );
        self
    }

    pub fn assert_failure(&self) -> &Self {
        assert!(
            !self.success,
            "expected command to fail, but it exited 0\n--- stdout ---\n{}\n--- stderr ---\n{}",
            self.stdout, self.stderr
        );
        self
    }

    pub fn stdout_json(&self) -> serde_json::Value {
        serde_json::from_str(&self.stdout).unwrap_or_else(|err| {
            panic!(
                "failed to parse stdout as JSON ({err}):\n--- stdout ---\n{}\n--- stderr ---\n{}",
                self.stdout, self.stderr
            )
        })
    }
}

/// Handle to a single Git worktree (either the primary repository checkout or a linked worktree).
#[derive(Debug, Clone)]
pub struct WorktreeHandle {
    path: PathBuf,
    grafr_bin: PathBuf,
    default_env: BTreeMap<String, String>,
}

const AMBIENT_GRAFR_ENV_OVERRIDES: &[&str] = &[
    "GRAFR_TRUST_STORE_PATH",
    "GRAFR_PREFERRED_PORT",
    "GRAFR_DAEMON_IDLE_TIMEOUT_SECS",
    "GRAFR_DAEMON_IDLE_TIMEOUT_MS",
    "GRAFR_LLM_ENDPOINT",
    "GRAFR_CLAUDE_CLI_BIN",
    "GRAFR_CODEX_CLI_BIN",
    "GRAFR_AGY_BIN",
    "GRAFR_OPENCODE_CLI_BIN",
    "GRAFR_CLI_ENRICH_TIMEOUT_SECS",
];

impl WorktreeHandle {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn grafr_dir(&self) -> PathBuf {
        self.path.join(".grafr")
    }

    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.default_env.insert(key.into(), value.into());
        self
    }

    pub fn write_file(&self, rel_path: impl AsRef<Path>, contents: impl AsRef<[u8]>) -> PathBuf {
        let full_path = self.path.join(rel_path);
        if let Some(parent) = full_path.parent() {
            fs::create_dir_all(parent).expect("create parent directories in test worktree");
        }
        fs::write(&full_path, contents).expect("write test file");
        full_path
    }

    pub fn read_file(&self, rel_path: impl AsRef<Path>) -> String {
        let full_path = self.path.join(rel_path);
        fs::read_to_string(&full_path)
            .unwrap_or_else(|err| panic!("failed reading {}: {err}", full_path.display()))
    }

    pub fn run_grafr(&self, args: &[&str]) -> CommandOutput {
        self.run_grafr_with_env(args, &[])
    }

    pub fn run_grafr_with_env(&self, args: &[&str], extra_env: &[(&str, &str)]) -> CommandOutput {
        let mut cmd = Command::new(&self.grafr_bin);
        cmd.current_dir(&self.path).args(args);
        for var in AMBIENT_GRAFR_ENV_OVERRIDES {
            cmd.env_remove(var);
        }
        for (k, v) in &self.default_env {
            cmd.env(k, v);
        }
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        let output = cmd
            .output()
            .unwrap_or_else(|err| panic!("failed to execute {}: {err}", self.grafr_bin.display()));
        CommandOutput::from_output(output)
    }

    pub fn git(&self, args: &[&str]) -> CommandOutput {
        let output = Command::new("git")
            .current_dir(&self.path)
            .args(args)
            .output()
            .expect("failed to execute git");
        CommandOutput::from_output(output)
    }

    pub fn git_commit_all(&self, message: &str) {
        self.git(&["add", "-A"]).assert_success();
        self.git(&["commit", "-m", message]).assert_success();
    }
}

/// Manages a temporary Git repository and any linked worktrees created during a test.
///
/// Deterministically shuts down all per-worktree background daemons on `Drop` before
/// removing temporary directories from disk.
pub struct TestWorkspace {
    _temp_dir: TempDir,
    worktrees_root: PathBuf,
    primary: WorktreeHandle,
    registered_worktrees: Mutex<Vec<PathBuf>>,
}

impl TestWorkspace {
    pub fn new() -> Result<Self> {
        Self::with_grafr_bin(resolve_grafr_binary()?)
    }

    pub fn with_grafr_bin(grafr_bin: PathBuf) -> Result<Self> {
        let temp_dir = tempfile::Builder::new().prefix("grafr-t-").tempdir()?;
        let repo_path = temp_dir.path().join("repo");
        let worktrees_root = temp_dir.path().join("wt");
        fs::create_dir_all(&repo_path)?;
        fs::create_dir_all(&worktrees_root)?;

        let primary = WorktreeHandle {
            path: repo_path.clone(),
            grafr_bin,
            default_env: BTreeMap::new(),
        };

        // Initialize real Git repository with isolated local identity and initial commit.
        let init_out = primary.git(&["init", "-b", "main"]);
        if !init_out.success {
            primary.git(&["init"]).assert_success();
            primary
                .git(&["symbolic-ref", "HEAD", "refs/heads/main"])
                .assert_success();
        }
        primary
            .git(&["config", "user.name", "Grafr Integration Test"])
            .assert_success();
        primary
            .git(&["config", "user.email", "test@grafr.dev"])
            .assert_success();
        primary
            .git(&["config", "commit.gpgsign", "false"])
            .assert_success();

        primary.write_file("README.md", "# Test Repository\n");
        primary.git_commit_all("chore: initial commit");

        Ok(Self {
            _temp_dir: temp_dir,
            worktrees_root,
            primary,
            registered_worktrees: Mutex::new(vec![repo_path]),
        })
    }

    /// Returns the temporary workspace root directory (outside any Git repository).
    pub fn non_git_dir(&self) -> PathBuf {
        let dir = self._temp_dir.path().join("outside-git");
        fs::create_dir_all(&dir).expect("create outside-git dir");
        dir
    }

    /// Returns a handle to the primary Git repository checkout.
    pub fn repo(&self) -> &WorktreeHandle {
        &self.primary
    }

    /// Path to the compiled `grafr` binary under test.
    pub fn grafr_bin(&self) -> &Path {
        &self.primary.grafr_bin
    }

    /// Creates a real linked Git worktree (`git worktree add -b <branch> <path>`) and registers
    /// it for automatic daemon cleanup when the `TestWorkspace` drops.
    pub fn add_worktree(&self, name: &str) -> WorktreeHandle {
        let wt_path = self.worktrees_root.join(name);
        let branch_name = format!("wt/{name}");
        let wt_str = wt_path.to_str().expect("valid UTF-8 worktree path");
        self.primary
            .git(&["worktree", "add", "-b", &branch_name, wt_str])
            .assert_success();

        self.registered_worktrees
            .lock()
            .expect("lock registered_worktrees")
            .push(wt_path.clone());

        WorktreeHandle {
            path: wt_path,
            grafr_bin: self.primary.grafr_bin.clone(),
            default_env: self.primary.default_env.clone(),
        }
    }

    /// Explicitly stops all background daemons across every worktree managed by this workspace.
    pub fn stop_all_daemons(&self) {
        let paths = self
            .registered_worktrees
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        for wt_path in paths {
            shutdown_worktree_daemon(&wt_path, &self.primary.grafr_bin);
        }
    }
}

impl Drop for TestWorkspace {
    fn drop(&mut self) {
        self.stop_all_daemons();
    }
}

#[derive(Debug, Deserialize)]
struct MinimalDaemonJson {
    pid: u32,
    socket: PathBuf,
    token: String,
}

fn shutdown_worktree_daemon(worktree_path: &Path, grafr_bin: &Path) {
    let grafr_dir = worktree_path.join(".grafr");
    if !grafr_dir.exists() {
        return;
    }

    let daemon_json_path = grafr_dir.join("daemon.json");
    let meta = fs::read_to_string(&daemon_json_path)
        .ok()
        .and_then(|raw| serde_json::from_str::<MinimalDaemonJson>(&raw).ok());

    // 1. Try direct graceful shutdown frame over the local IPC endpoint if metadata is readable.
    if let Some(ref m) = meta {
        let payload = serde_json::json!({
            "token": m.token,
            "request": { "type": "Shutdown" }
        });
        #[cfg(unix)]
        if let Ok(mut stream) = UnixStream::connect(&m.socket) {
            let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
            let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
            let _ = writeln!(stream, "{payload}");
            let _ = stream.flush();
        }
        #[cfg(windows)]
        if let Ok(mut stream) = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&m.socket)
        {
            let _ = writeln!(stream, "{payload}");
            let _ = stream.flush();
        }
    }

    // 2. Also invoke `grafr daemon stop` if the metadata/socket still exists and binary is available.
    if (daemon_json_path.exists() || grafr_dir.join("daemon.sock").exists()) && grafr_bin.exists() {
        let _ = Command::new(grafr_bin)
            .current_dir(worktree_path)
            .args(["daemon", "stop"])
            .output();
    }

    // 3. Wait for recorded daemon PID to exit cleanly, escalating to SIGTERM/SIGKILL (or taskkill) if wedged.
    if let Some(m) = meta
        && m.pid != std::process::id()
    {
        let deadline = Instant::now() + Duration::from_millis(1500);
        while Instant::now() < deadline {
            if !is_grafr_process_alive(m.pid) {
                return;
            }
            thread::sleep(Duration::from_millis(15));
        }

        if is_grafr_process_alive(m.pid) {
            let pid_str = m.pid.to_string();
            #[cfg(unix)]
            {
                let _ = Command::new("kill").args(["-TERM", &pid_str]).output();
                let term_deadline = Instant::now() + Duration::from_millis(500);
                while Instant::now() < term_deadline {
                    if !is_grafr_process_alive(m.pid) {
                        return;
                    }
                    thread::sleep(Duration::from_millis(15));
                }
                if is_grafr_process_alive(m.pid) {
                    let _ = Command::new("kill").args(["-KILL", &pid_str]).output();
                }
            }
            #[cfg(windows)]
            {
                let _ = Command::new("taskkill")
                    .args(["/PID", &pid_str, "/F"])
                    .output();
            }
        }
    }
}

/// Checks whether a given PID belongs to a live (non-zombie) `grafr` process.
pub fn is_grafr_process_alive(pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    {
        let proc_dir = PathBuf::from(format!("/proc/{pid}"));
        if !proc_dir.exists() {
            return false;
        }

        // Ignore zombie processes whose parent hasn't reaped yet.
        if let Ok(stat) = fs::read_to_string(proc_dir.join("stat"))
            && let Some(rparen) = stat.rfind(')')
            && let Some(state_char) = stat[rparen + 1..].trim_start().chars().next()
            && state_char == 'Z'
        {
            return false;
        }

        if let Ok(cmdline) = fs::read(proc_dir.join("cmdline")) {
            let text = String::from_utf8_lossy(&cmdline);
            return text.contains("grafr");
        }

        false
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
        text.contains(&format!("\"{pid}\"")) && text.to_ascii_lowercase().contains("grafr")
    }
}

/// Locates the workspace `grafr` binary across Cargo integration tests and unit tests.
pub fn resolve_grafr_binary() -> Result<PathBuf> {
    if let Ok(explicit) = std::env::var("CARGO_BIN_EXE_grafr") {
        let p = PathBuf::from(explicit);
        if p.exists() {
            return Ok(p);
        }
    }
    if let Ok(explicit) = std::env::var("GRAFR_BIN") {
        let p = PathBuf::from(explicit);
        if p.exists() {
            return Ok(p);
        }
    }

    // Fallback: inspect sibling of `current_exe()` (e.g. `target/debug/deps/test-*` -> `target/debug/grafr`).
    let current_exe = std::env::current_exe().context("resolve current test executable path")?;
    if let Some(deps_dir) = current_exe.parent() {
        let candidate_in_parent = deps_dir
            .parent()
            .map(|target_dir| target_dir.join(format!("grafr{}", std::env::consts::EXE_SUFFIX)));
        if let Some(p) = candidate_in_parent
            && p.exists()
        {
            return Ok(p);
        }
        let candidate_direct = deps_dir.join(format!("grafr{}", std::env::consts::EXE_SUFFIX));
        if candidate_direct.exists() {
            return Ok(candidate_direct);
        }
    }

    bail!("could not locate compiled `grafr` binary; set CARGO_BIN_EXE_grafr or build grafr-cli")
}

/// Deterministic offline `LlmProvider` test double for Tier-3 enrichment tests.
#[derive(Debug, Clone)]
pub struct FakeLlmProvider {
    provider: String,
    model: String,
    tokens_per_entity: TokenUsage,
    recorded_requests: Arc<Mutex<Vec<EnrichmentRequest>>>,
    fixed_response: Option<EnrichmentResponse>,
}

impl Default for FakeLlmProvider {
    fn default() -> Self {
        Self::new("fake-offline", "grafr-deterministic-v1")
    }
}

impl FakeLlmProvider {
    pub fn new(provider: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            provider: provider.into(),
            model: model.into(),
            tokens_per_entity: TokenUsage {
                input_tokens: 120,
                output_tokens: 45,
            },
            recorded_requests: Arc::new(Mutex::new(Vec::new())),
            fixed_response: None,
        }
    }

    pub fn with_fixed_response(mut self, response: EnrichmentResponse) -> Self {
        self.fixed_response = Some(response);
        self
    }

    pub fn with_tokens_per_entity(mut self, input_tokens: u64, output_tokens: u64) -> Self {
        self.tokens_per_entity = TokenUsage {
            input_tokens,
            output_tokens,
        };
        self
    }

    pub fn recorded_requests(&self) -> Vec<EnrichmentRequest> {
        self.recorded_requests
            .lock()
            .expect("lock recorded_requests")
            .clone()
    }
}

impl LlmProvider for FakeLlmProvider {
    fn provider_name(&self) -> &str {
        &self.provider
    }

    fn model_name(&self) -> &str {
        &self.model
    }

    fn estimate_tokens(&self, request: &EnrichmentRequest) -> TokenUsage {
        let count = (request.entities.len() as u64).max(1);
        let vocab_overhead = (request.existing_concepts.len() as u64) * 15;
        TokenUsage {
            input_tokens: count * self.tokens_per_entity.input_tokens + vocab_overhead,
            output_tokens: count * self.tokens_per_entity.output_tokens,
        }
    }

    fn induce_domain_semantics<'a>(
        &'a self,
        request: &'a EnrichmentRequest,
    ) -> BoxFuture<'a, Result<EnrichmentResponse, LlmProviderError>> {
        Box::pin(async move {
            self.recorded_requests
                .lock()
                .expect("lock recorded_requests")
                .push(request.clone());

            if let Some(ref fixed) = self.fixed_response {
                return Ok(fixed.clone());
            }

            let usage = self.estimate_tokens(request);
            let mut proposed_concepts = Vec::new();
            let mut proposed_bindings = Vec::new();

            for entity in &request.entities {
                // Reuse first matching existing concept by path segment if available; otherwise propose one deterministically.
                let first_segment = entity
                    .repo_path
                    .split('/')
                    .find(|seg| !seg.is_empty() && *seg != "src")
                    .unwrap_or("core")
                    .trim_end_matches(".rs")
                    .trim_end_matches(".ts")
                    .trim_end_matches(".py")
                    .to_ascii_lowercase();

                let existing_slug = request.existing_concepts.iter().find_map(|c| {
                    if c.pref_label.to_ascii_lowercase().contains(&first_segment)
                        || c.concept_iri.ends_with(&first_segment)
                    {
                        c.concept_iri.rsplit(':').next().map(ToOwned::to_owned)
                    } else {
                        None
                    }
                });

                let slug = if let Some(s) = existing_slug {
                    s
                } else {
                    if !proposed_concepts
                        .iter()
                        .any(|c: &DomainConceptProposal| c.slug == first_segment)
                    {
                        proposed_concepts.push(DomainConceptProposal {
                            slug: first_segment.clone(),
                            pref_label: format!(
                                "{}{}",
                                first_segment[..1].to_ascii_uppercase(),
                                &first_segment[1..]
                            ),
                            alt_labels: Vec::new(),
                            broader_slugs: Vec::new(),
                            definition: Some(format!(
                                "Deterministic domain concept induced for {first_segment}."
                            )),
                        });
                    }
                    first_segment
                };

                proposed_bindings.push(SemanticBindingProposal {
                    subject_entity_iri: entity.entity_iri.clone(),
                    concept_slug: slug,
                    rationale: Some(format!(
                        "Deterministic binding for {}",
                        entity.qualified_name
                    )),
                });
            }

            Ok(EnrichmentResponse {
                proposed_concepts,
                proposed_bindings,
                usage,
            })
        })
    }
}

/// Thread-safe in-memory `SecretStore` replacing the OS desktop keyring in headless tests.
#[derive(Debug, Clone, Default)]
pub struct InMemorySecretStore {
    secrets: Arc<RwLock<BTreeMap<(String, String), String>>>,
}

impl InMemorySecretStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_secret(
        self,
        service: impl Into<String>,
        account: impl Into<String>,
        secret: impl Into<String>,
    ) -> Self {
        self.set_secret(&service.into(), &account.into(), &secret.into())
            .expect("insert in-memory secret");
        self
    }
}

impl SecretStore for InMemorySecretStore {
    fn get_secret(&self, service: &str, account: &str) -> Result<Option<String>, SecretStoreError> {
        let guard = self.secrets.read().expect("read in-memory secret store");
        Ok(guard
            .get(&(service.to_string(), account.to_string()))
            .cloned())
    }

    fn set_secret(
        &self,
        service: &str,
        account: &str,
        secret: &str,
    ) -> Result<(), SecretStoreError> {
        let mut guard = self.secrets.write().expect("write in-memory secret store");
        guard.insert(
            (service.to_string(), account.to_string()),
            secret.to_string(),
        );
        Ok(())
    }

    fn delete_secret(&self, service: &str, account: &str) -> Result<(), SecretStoreError> {
        let mut guard = self.secrets.write().expect("write in-memory secret store");
        guard.remove(&(service.to_string(), account.to_string()));
        Ok(())
    }
}
