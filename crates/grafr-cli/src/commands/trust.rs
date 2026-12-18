use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};

use anyhow::Context;
use clap::{Args, Subcommand};
use grafr_core::scaffold::find_worktree_root;
use grafr_verify::trust::{grant_trust, revoke_trust, trust_status};

#[derive(Debug, Args)]
pub struct TrustArgs {
    /// Non-interactively confirm human trust for this repository's Behavioral Gate commands
    #[arg(long, short = 'y')]
    pub yes: bool,

    /// Emit machine-readable JSON output
    #[arg(long)]
    pub json: bool,

    /// Optional repository/worktree directory (defaults to current working directory)
    #[arg(long)]
    pub path: Option<PathBuf>,

    #[command(subcommand)]
    pub action: Option<TrustAction>,
}

#[derive(Debug, Subcommand)]
pub enum TrustAction {
    /// Inspect whether Behavioral Gate commands are trusted for this repository
    Status {
        #[arg(long)]
        json: bool,

        #[arg(long)]
        path: Option<PathBuf>,
    },

    /// Revoke recorded Behavioral Gate command trust for this repository
    Revoke {
        #[arg(long)]
        json: bool,

        #[arg(long)]
        path: Option<PathBuf>,
    },

    /// Record human trust for Behavioral Gate commands in this repository
    Grant {
        #[arg(long, short = 'y')]
        yes: bool,

        #[arg(long)]
        json: bool,

        #[arg(long)]
        path: Option<PathBuf>,
    },
}

pub fn run(args: TrustArgs) -> anyhow::Result<()> {
    match args.action {
        Some(TrustAction::Status { json, path }) => {
            let worktree = resolve_worktree(path.or(args.path))?;
            let report = trust_status(&worktree)?;
            if json || args.json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!(
                    "Trust status for {}: {} (trusted={}, commands={})",
                    report.worktree.display(),
                    report.status,
                    report.trusted,
                    report.commands.len()
                );
            }
            Ok(())
        }
        Some(TrustAction::Revoke { json, path }) => {
            let worktree = resolve_worktree(path.or(args.path))?;
            let report = revoke_trust(&worktree)?;
            if json || args.json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!(
                    "Revoked Behavioral Gate trust for {}",
                    report.worktree.display()
                );
            }
            Ok(())
        }
        Some(TrustAction::Grant { yes, json, path }) => {
            let worktree = resolve_worktree(path.or(args.path))?;
            run_grant(&worktree, yes || args.yes, json || args.json)
        }
        None => {
            let worktree = resolve_worktree(args.path)?;
            run_grant(&worktree, args.yes, args.json)
        }
    }
}

fn resolve_worktree(path: Option<PathBuf>) -> anyhow::Result<PathBuf> {
    let start_dir = match path {
        Some(p) => p,
        None => std::env::current_dir().context("determine current working directory")?,
    };
    Ok(find_worktree_root(&start_dir)?)
}

fn run_grant(worktree: &Path, yes: bool, json: bool) -> anyhow::Result<()> {
    if !yes {
        if !io::stdin().is_terminal() {
            anyhow::bail!(
                "refusing to trust Behavioral Gate commands without an interactive terminal; re-run interactively or pass `grafr trust --yes`"
            );
        }
        let current = trust_status(worktree)?;
        eprintln!(
            "Trust Behavioral Gate commands in {}/.grafr/config.toml?",
            current.worktree.display()
        );
        for cmd in &current.commands {
            eprintln!("  - {cmd}");
        }
        eprint!("Proceed? [y/N]: ");
        io::stderr().flush()?;
        let mut answer = String::new();
        io::stdin().read_line(&mut answer)?;
        let normalized = answer.trim().to_ascii_lowercase();
        if normalized != "y" && normalized != "yes" {
            anyhow::bail!("trust confirmation aborted");
        }
    }

    let report = grant_trust(worktree)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!(
            "Trusted Behavioral Gate commands for {} (digest={})",
            report.worktree.display(),
            report.verification_digest
        );
    }
    Ok(())
}
