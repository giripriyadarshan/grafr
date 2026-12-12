//! Trusted Behavioral Gate command runner for configured typecheck, lint, and test suites.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Instant;

use grafr_core::config::GrafrConfig;

use crate::report::{BehavioralCommandResult, BehavioralGateReport, VerifyError};
use crate::trust::trust_status;

pub fn evaluate_behavioral_gate(worktree_root: &Path) -> Result<BehavioralGateReport, VerifyError> {
    let config_path = worktree_root.join(".grafr/config.toml");
    let cfg = if config_path.is_file() {
        GrafrConfig::load(&config_path)?
    } else {
        GrafrConfig::default()
    };

    let mut ordered_commands: Vec<(&'static str, String)> = Vec::new();
    for cmd in &cfg.verification.typecheck {
        if !cmd.trim().is_empty() {
            ordered_commands.push(("typecheck", cmd.clone()));
        }
    }
    for cmd in &cfg.verification.lint {
        if !cmd.trim().is_empty() {
            ordered_commands.push(("lint", cmd.clone()));
        }
    }
    for cmd in &cfg.verification.test {
        if !cmd.trim().is_empty() {
            ordered_commands.push(("test", cmd.clone()));
        }
    }

    if ordered_commands.is_empty() {
        return Ok(BehavioralGateReport {
            passed: true,
            skipped: true,
            trusted: false,
            trust_status: "not_required".to_string(),
            configured_commands: 0,
            results: Vec::new(),
            error: None,
        });
    }

    let trust = trust_status(worktree_root)?;
    if !trust.trusted {
        let reason = if trust.status == "config_changed" {
            format!(
                "refusing to execute {} Behavioral Gate command(s): [verification] commands in .grafr/config.toml changed since trust was granted; inspect .grafr/config.toml and re-run `grafr trust --yes`",
                ordered_commands.len()
            )
        } else {
            format!(
                "refusing to execute {} Behavioral Gate command(s) in untrusted repository; inspect .grafr/config.toml and run `grafr trust --yes`",
                ordered_commands.len()
            )
        };
        return Ok(BehavioralGateReport {
            passed: false,
            skipped: false,
            trusted: false,
            trust_status: trust.status,
            configured_commands: ordered_commands.len(),
            results: Vec::new(),
            error: Some(reason),
        });
    }

    let mut results = Vec::with_capacity(ordered_commands.len());
    for (phase, command_str) in &ordered_commands {
        let started = Instant::now();
        let output = spawn_shell_command(worktree_root, command_str)?;
        let duration_ms = started.elapsed().as_millis() as u64;
        results.push(BehavioralCommandResult {
            phase: (*phase).to_string(),
            command: command_str.clone(),
            passed: output.status.success(),
            exit_code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            duration_ms,
        });
    }

    let passed = results.iter().all(|r| r.passed);
    Ok(BehavioralGateReport {
        passed,
        skipped: false,
        trusted: true,
        trust_status: "trusted".to_string(),
        configured_commands: ordered_commands.len(),
        results,
        error: None,
    })
}

fn spawn_shell_command(
    worktree_root: &Path,
    command_str: &str,
) -> Result<std::process::Output, std::io::Error> {
    #[cfg(windows)]
    let mut cmd = {
        let mut c = Command::new("cmd");
        c.args(["/C", command_str]);
        c
    };

    #[cfg(not(windows))]
    let mut cmd = {
        let mut c = Command::new("sh");
        c.args(["-c", command_str]);
        c
    };

    cmd.current_dir(worktree_root)
        .stdin(Stdio::null())
        .output()
}
