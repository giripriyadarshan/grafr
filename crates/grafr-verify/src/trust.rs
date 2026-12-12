//! Per-repository human trust ledger stored strictly outside the repository tree.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use grafr_core::config::{GrafrConfig, VerificationConfig};
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use crate::report::VerifyError;

pub const TRUST_STORE_ENV_VAR: &str = "GRAFR_TRUST_STORE_PATH";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustStatusReport {
    pub trusted: bool,
    pub status: String,
    pub worktree: PathBuf,
    pub store_path: PathBuf,
    pub verification_digest: String,
    pub recorded_digest: Option<String>,
    pub commands: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TrustLedgerFile {
    #[serde(default = "default_ledger_version")]
    version: u32,
    #[serde(default)]
    repositories: BTreeMap<String, TrustedRepositoryRecord>,
}

const fn default_ledger_version() -> u32 {
    1
}

impl Default for TrustLedgerFile {
    fn default() -> Self {
        Self {
            version: default_ledger_version(),
            repositories: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TrustedRepositoryRecord {
    worktree: String,
    verification_digest: String,
    commands: Vec<String>,
    trusted_at_unix_secs: u64,
}

/// Inspects Behavioral Gate trust state for `worktree_root` against the external trust ledger.
pub fn trust_status(worktree_root: &Path) -> Result<TrustStatusReport, VerifyError> {
    let (canonical_root, store_path, verification_cfg) = prepare_trust_context(worktree_root)?;
    let current_digest = compute_verification_digest(&verification_cfg);
    let commands = flatten_verification_commands(&verification_cfg);
    let ledger = load_ledger(&store_path)?;
    let key = canonical_root.to_string_lossy().into_owned();

    let (trusted, status, recorded_digest) = match ledger.repositories.get(&key) {
        None => (false, "untrusted".to_string(), None),
        Some(record) if record.verification_digest == current_digest => (
            true,
            "trusted".to_string(),
            Some(record.verification_digest.clone()),
        ),
        Some(record) => (
            false,
            "config_changed".to_string(),
            Some(record.verification_digest.clone()),
        ),
    };

    Ok(TrustStatusReport {
        trusted,
        status,
        worktree: canonical_root,
        store_path,
        verification_digest: current_digest,
        recorded_digest,
        commands,
    })
}

/// Records explicit human trust for `worktree_root`'s canonical path and `[verification]` config digest.
pub fn grant_trust(worktree_root: &Path) -> Result<TrustStatusReport, VerifyError> {
    let (canonical_root, store_path, verification_cfg) = prepare_trust_context(worktree_root)?;
    let current_digest = compute_verification_digest(&verification_cfg);
    let commands = flatten_verification_commands(&verification_cfg);

    let mut ledger = load_ledger(&store_path)?;
    let key = canonical_root.to_string_lossy().into_owned();
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    ledger.repositories.insert(
        key.clone(),
        TrustedRepositoryRecord {
            worktree: key,
            verification_digest: current_digest.clone(),
            commands: commands.clone(),
            trusted_at_unix_secs: now_secs,
        },
    );
    write_ledger_0600(&store_path, &ledger)?;

    Ok(TrustStatusReport {
        trusted: true,
        status: "trusted".to_string(),
        worktree: canonical_root,
        store_path,
        verification_digest: current_digest.clone(),
        recorded_digest: Some(current_digest),
        commands,
    })
}

/// Revokes recorded Behavioral Gate trust for `worktree_root` in the external trust ledger.
pub fn revoke_trust(worktree_root: &Path) -> Result<TrustStatusReport, VerifyError> {
    let (canonical_root, store_path, verification_cfg) = prepare_trust_context(worktree_root)?;
    let current_digest = compute_verification_digest(&verification_cfg);
    let commands = flatten_verification_commands(&verification_cfg);

    if store_path.exists() {
        let mut ledger = load_ledger(&store_path)?;
        let key = canonical_root.to_string_lossy().into_owned();
        if ledger.repositories.remove(&key).is_some() {
            write_ledger_0600(&store_path, &ledger)?;
        }
    }

    Ok(TrustStatusReport {
        trusted: false,
        status: "untrusted".to_string(),
        worktree: canonical_root,
        store_path,
        verification_digest: current_digest,
        recorded_digest: None,
        commands,
    })
}

pub fn compute_verification_digest(cfg: &VerificationConfig) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"grafr:verification-config:v1\0");
    for (phase, cmds) in [
        ("typecheck", &cfg.typecheck),
        ("lint", &cfg.lint),
        ("test", &cfg.test),
    ] {
        hasher.update(phase.as_bytes());
        hasher.update(b"\0");
        hasher.update(&(cmds.len() as u64).to_le_bytes());
        for cmd in cmds {
            hasher.update(&(cmd.len() as u64).to_le_bytes());
            hasher.update(cmd.as_bytes());
            hasher.update(b"\0");
        }
    }
    format!("blake3:{}", hasher.finalize().to_hex())
}

pub fn flatten_verification_commands(cfg: &VerificationConfig) -> Vec<String> {
    let mut out =
        Vec::with_capacity(cfg.typecheck.len() + cfg.lint.len() + cfg.test.len());
    for cmd in &cfg.typecheck {
        out.push(format!("typecheck: {cmd}"));
    }
    for cmd in &cfg.lint {
        out.push(format!("lint: {cmd}"));
    }
    for cmd in &cfg.test {
        out.push(format!("test: {cmd}"));
    }
    out
}

fn prepare_trust_context(
    worktree_root: &Path,
) -> Result<(PathBuf, PathBuf, VerificationConfig), VerifyError> {
    let canonical_root =
        fs::canonicalize(worktree_root).unwrap_or_else(|_| worktree_root.to_path_buf());
    let grafr_dir = canonical_root.join(".grafr");
    if !grafr_dir.join("ontology.ttl").is_file() && !grafr_dir.join("config.toml").is_file() {
        return Err(VerifyError::NotInitialized(
            canonical_root.display().to_string(),
        ));
    }

    let config_path = grafr_dir.join("config.toml");
    let cfg = if config_path.is_file() {
        GrafrConfig::load(&config_path)?
    } else {
        GrafrConfig::default()
    };

    let store_path = resolve_trust_store_path(&canonical_root)?;
    Ok((canonical_root, store_path, cfg.verification))
}

/// Resolves the external trust ledger file path:
/// 1. `GRAFR_TRUST_STORE_PATH` override if set and non-empty
/// 2. Platform user data directory (`$XDG_DATA_HOME/grafr/trust.json` or `$HOME/.local/share/grafr/trust.json`)
///
/// Rejects any path located inside `canonical_worktree` so a repository can never carry its own trust record.
pub fn resolve_trust_store_path(canonical_worktree: &Path) -> Result<PathBuf, VerifyError> {
    let raw_path = if let Ok(explicit) = std::env::var(TRUST_STORE_ENV_VAR)
        && !explicit.trim().is_empty()
    {
        PathBuf::from(explicit.trim())
    } else if let Ok(xdg) = std::env::var("XDG_DATA_HOME")
        && !xdg.trim().is_empty()
    {
        PathBuf::from(xdg.trim()).join("grafr/trust.json")
    } else if cfg!(target_os = "macos")
        && let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        PathBuf::from(home.trim()).join("Library/Application Support/grafr/trust.json")
    } else if cfg!(target_os = "windows")
        && let Ok(appdata) = std::env::var("LOCALAPPDATA").or_else(|_| std::env::var("APPDATA"))
        && !appdata.trim().is_empty()
    {
        PathBuf::from(appdata.trim()).join("grafr/trust.json")
    } else if let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        PathBuf::from(home.trim()).join(".local/share/grafr/trust.json")
    } else {
        return Err(VerifyError::Trust(
            "unable to determine user data directory for Grafr trust ledger (set GRAFR_TRUST_STORE_PATH or HOME)".to_string(),
        ));
    };

    let normalized_check = if raw_path.exists() {
        fs::canonicalize(&raw_path).unwrap_or_else(|_| raw_path.clone())
    } else if let Some(parent) = raw_path.parent()
        && parent.exists()
    {
        let canon_parent = fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
        match raw_path.file_name() {
            Some(fname) => canon_parent.join(fname),
            None => raw_path.clone(),
        }
    } else {
        raw_path.clone()
    };

    if normalized_check.starts_with(canonical_worktree) {
        return Err(VerifyError::Trust(format!(
            "trust ledger path '{}' must reside outside repository worktree '{}'",
            normalized_check.display(),
            canonical_worktree.display()
        )));
    }

    Ok(raw_path)
}

fn load_ledger(store_path: &Path) -> Result<TrustLedgerFile, VerifyError> {
    if !store_path.exists() {
        return Ok(TrustLedgerFile::default());
    }
    let raw = fs::read_to_string(store_path)?;
    if raw.trim().is_empty() {
        return Ok(TrustLedgerFile::default());
    }
    let parsed: TrustLedgerFile = serde_json::from_str(&raw)?;
    Ok(parsed)
}

fn write_ledger_0600(store_path: &Path, ledger: &TrustLedgerFile) -> Result<(), VerifyError> {
    let parent = store_path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;

    let mut temp = NamedTempFile::new_in(parent)?;
    set_0600_permissions(temp.path())?;

    let mut encoded = serde_json::to_vec_pretty(ledger)?;
    encoded.push(b'\n');
    temp.write_all(&encoded)?;
    temp.as_file().sync_all()?;
    temp.persist(store_path)
        .map_err(|err| VerifyError::Io(err.error))?;
    set_0600_permissions(store_path)?;
    Ok(())
}

#[cfg(unix)]
fn set_0600_permissions(path: &Path) -> Result<(), std::io::Error> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
fn set_0600_permissions(_path: &Path) -> Result<(), std::io::Error> {
    Ok(())
}
