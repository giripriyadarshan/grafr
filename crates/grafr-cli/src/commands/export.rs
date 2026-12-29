use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::Context;
use clap::{Args, Subcommand, ValueEnum};
use grafr_core::daemon::client::DaemonClient;
use grafr_core::daemon::protocol::{IpcPayload, IpcRequest};
use grafr_core::scaffold::find_worktree_root;
use grafr_core::store::GrafrStore;
use grafr_semantic::SemanticIndexer;
use grafr_server::export::{
    StaticPortalSnapshot, build_static_portal_snapshot, export_html_portal,
    validate_redacted_portal_snapshot,
};
use grafr_server::export_docs::{
    export_architecture_dossier, export_mermaid_diagram, export_svg_diagram,
};

use crate::commands::daemon::fetch_daemon_http;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub enum ExportLensArg {
    #[default]
    Domain,
    Role,
    Contract,
}

impl ExportLensArg {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Domain => "domain",
            Self::Role => "role",
            Self::Contract => "contract",
        }
    }
}

#[derive(Debug, Args)]
pub struct ExportArgs {
    #[command(subcommand)]
    pub format: ExportFormat,
}

#[derive(Debug, Subcommand)]
pub enum ExportFormat {
    /// Export a zero-server offline HTML Manager Portal (directory bundle or `--single-file`)
    Html {
        /// Output directory path (or `.html` file path when `--single-file` is set)
        #[arg(long)]
        out: PathBuf,

        /// Package into a single self-contained `.html` file with inlined CSS, JS importmap, and snapshot
        #[arg(long)]
        single_file: bool,

        /// Strip all raw source snippets, signatures, and host paths (`grafr-kernel::redaction`)
        #[arg(long)]
        redact_source: bool,

        /// Read canonical `.grafr/` graphs via lock-free ephemeral store without spawning a daemon
        #[arg(long)]
        offline: bool,

        /// Optional repository/worktree directory (defaults to current working directory)
        #[arg(long)]
        path: Option<PathBuf>,
    },

    /// Export a deterministic Mermaid C4 diagram (`flowchart TD`) to `<path>` or `-` for stdout
    Mermaid {
        /// Output file path (or `-` for stdout)
        #[arg(long)]
        out: PathBuf,

        /// C4 hierarchy level (`1`, `2`, or `3`)
        #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u8).range(1..=3))]
        level: u8,

        /// Architectural lens (`domain`, `role`, or `contract`)
        #[arg(long, value_enum, default_value_t = ExportLensArg::Domain)]
        lens: ExportLensArg,

        /// Optional parent Domain Concept, Cluster, or Module IRI to scope the diagram
        #[arg(long)]
        parent: Option<String>,

        /// Read canonical `.grafr/` graphs via lock-free ephemeral store without spawning a daemon
        #[arg(long)]
        offline: bool,

        /// Optional repository/worktree directory (defaults to current working directory)
        #[arg(long)]
        path: Option<PathBuf>,
    },

    /// Export a deterministic self-contained vector SVG C4 diagram to `<path>` or `-` for stdout
    Svg {
        /// Output file path (or `-` for stdout)
        #[arg(long)]
        out: PathBuf,

        /// C4 hierarchy level (`1`, `2`, or `3`)
        #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u8).range(1..=3))]
        level: u8,

        /// Architectural lens (`domain`, `role`, or `contract`)
        #[arg(long, value_enum, default_value_t = ExportLensArg::Domain)]
        lens: ExportLensArg,

        /// Optional parent Domain Concept, Cluster, or Module IRI to scope the diagram
        #[arg(long)]
        parent: Option<String>,

        /// Read canonical `.grafr/` graphs via lock-free ephemeral store without spawning a daemon
        #[arg(long)]
        offline: bool,

        /// Optional repository/worktree directory (defaults to current working directory)
        #[arg(long)]
        path: Option<PathBuf>,
    },

    /// Export a plain-English Markdown Architecture Dossier to `<path>` or `-` for stdout
    Dossier {
        /// Output file path (or `-` for stdout)
        #[arg(long)]
        out: PathBuf,

        /// Strip all raw source snippets, signatures, and host paths (`grafr-kernel::redaction`)
        #[arg(long)]
        redact_source: bool,

        /// Read canonical `.grafr/` graphs via lock-free ephemeral store without spawning a daemon
        #[arg(long)]
        offline: bool,

        /// Optional repository/worktree directory (defaults to current working directory)
        #[arg(long)]
        path: Option<PathBuf>,
    },
}

pub fn run(args: ExportArgs) -> anyhow::Result<()> {
    match args.format {
        ExportFormat::Html {
            out,
            single_file,
            redact_source,
            offline,
            path,
        } => {
            if out == Path::new("-") {
                anyhow::bail!("`grafr export html` requires a filesystem path for `--out`");
            }
            let worktree_root = resolve_worktree(path)?;
            let snapshot = if offline {
                let store = open_and_index_ephemeral(&worktree_root)?;
                build_static_portal_snapshot(&store, &worktree_root, redact_source, false)
                    .map_err(|e| anyhow::anyhow!(e))?
            } else {
                let client = sync_worktree_daemon(&worktree_root)?;
                let route = format!("/api/v1/export/snapshot?redact_source={redact_source}");
                match fetch_daemon_http(&client.metadata_path(), &route) {
                    Ok(bytes) => {
                        let snap: StaticPortalSnapshot = serde_json::from_slice(&bytes)
                            .context("parse StaticPortalSnapshot from daemon")?;
                        if redact_source {
                            validate_redacted_portal_snapshot(&snap, &worktree_root)
                                .map_err(|e| anyhow::anyhow!(e))?;
                        }
                        snap
                    }
                    Err(_) => {
                        let store = open_and_index_ephemeral(&worktree_root)?;
                        build_static_portal_snapshot(&store, &worktree_root, redact_source, false)
                            .map_err(|e| anyhow::anyhow!(e))?
                    }
                }
            };

            export_html_portal(&snapshot, &out, single_file).map_err(|e| anyhow::anyhow!(e))?;
            println!(
                "Exported {} Manager Portal to {}",
                if single_file {
                    "single-file"
                } else {
                    "directory"
                },
                out.display()
            );
            Ok(())
        }

        ExportFormat::Mermaid {
            out,
            level,
            lens,
            parent,
            offline,
            path,
        } => {
            let worktree_root = resolve_worktree(path)?;
            let lens_str = lens.as_str();
            let content = if offline {
                let store = open_and_index_ephemeral(&worktree_root)?;
                export_mermaid_diagram(&store, &worktree_root, level, lens_str, parent.as_deref())
                    .map_err(|e| anyhow::anyhow!(e))?
            } else {
                let client = sync_worktree_daemon(&worktree_root)?;
                let mut route = format!("/api/v1/export/mermaid?level={level}&lens={lens_str}");
                if let Some(ref p) = parent {
                    route.push_str("&parent=");
                    route.push_str(&percent_encode_query(p));
                }
                match fetch_daemon_http(&client.metadata_path(), &route) {
                    Ok(bytes) => String::from_utf8(bytes)
                        .context("daemon Mermaid export response is not valid UTF-8")?,
                    Err(_) => {
                        let store = open_and_index_ephemeral(&worktree_root)?;
                        export_mermaid_diagram(
                            &store,
                            &worktree_root,
                            level,
                            lens_str,
                            parent.as_deref(),
                        )
                        .map_err(|e| anyhow::anyhow!(e))?
                    }
                }
            };
            write_text_output(&out, &content)
        }

        ExportFormat::Svg {
            out,
            level,
            lens,
            parent,
            offline,
            path,
        } => {
            let worktree_root = resolve_worktree(path)?;
            let lens_str = lens.as_str();
            let content = if offline {
                let store = open_and_index_ephemeral(&worktree_root)?;
                export_svg_diagram(&store, &worktree_root, level, lens_str, parent.as_deref())
                    .map_err(|e| anyhow::anyhow!(e))?
            } else {
                let client = sync_worktree_daemon(&worktree_root)?;
                let mut route = format!("/api/v1/export/svg?level={level}&lens={lens_str}");
                if let Some(ref p) = parent {
                    route.push_str("&parent=");
                    route.push_str(&percent_encode_query(p));
                }
                match fetch_daemon_http(&client.metadata_path(), &route) {
                    Ok(bytes) => String::from_utf8(bytes)
                        .context("daemon SVG export response is not valid UTF-8")?,
                    Err(_) => {
                        let store = open_and_index_ephemeral(&worktree_root)?;
                        export_svg_diagram(
                            &store,
                            &worktree_root,
                            level,
                            lens_str,
                            parent.as_deref(),
                        )
                        .map_err(|e| anyhow::anyhow!(e))?
                    }
                }
            };
            write_text_output(&out, &content)
        }

        ExportFormat::Dossier {
            out,
            redact_source,
            offline,
            path,
        } => {
            let worktree_root = resolve_worktree(path)?;
            let content = if offline {
                let store = open_and_index_ephemeral(&worktree_root)?;
                export_architecture_dossier(&store, &worktree_root, redact_source)
                    .map_err(|e| anyhow::anyhow!(e))?
            } else {
                let client = sync_worktree_daemon(&worktree_root)?;
                let route = format!("/api/v1/export/dossier?redact_source={redact_source}");
                match fetch_daemon_http(&client.metadata_path(), &route) {
                    Ok(bytes) => String::from_utf8(bytes)
                        .context("daemon dossier export response is not valid UTF-8")?,
                    Err(_) => {
                        let store = open_and_index_ephemeral(&worktree_root)?;
                        export_architecture_dossier(&store, &worktree_root, redact_source)
                            .map_err(|e| anyhow::anyhow!(e))?
                    }
                }
            };
            write_text_output(&out, &content)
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

fn open_and_index_ephemeral(worktree_root: &Path) -> anyhow::Result<GrafrStore> {
    let store = GrafrStore::open_ephemeral(worktree_root)
        .context("open lock-free ephemeral Oxigraph store")?;
    let indexer = SemanticIndexer::new();
    indexer
        .index_and_reconcile(worktree_root, &store)
        .context("index worktree into ephemeral store")?;
    Ok(store)
}

fn sync_worktree_daemon(worktree_root: &Path) -> anyhow::Result<DaemonClient> {
    let exe = std::env::current_exe().context("resolve current grafr binary path")?;
    let client = DaemonClient::for_worktree(worktree_root);
    match client.send_or_spawn(&exe, IpcRequest::IndexWorktree)? {
        IpcPayload::WorktreeIndexed(_) => Ok(client),
        _ => anyhow::bail!("unexpected response from worktree daemon during sync"),
    }
}

fn write_text_output(out: &Path, content: &str) -> anyhow::Result<()> {
    if out == Path::new("-") {
        print!("{content}");
        if !content.ends_with('\n') {
            println!();
        }
        std::io::stdout().flush()?;
        return Ok(());
    }
    if let Some(parent) = out.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .with_context(|| format!("create parent directory for {}", out.display()))?;
    }
    fs::write(out, content).with_context(|| format!("write export output to {}", out.display()))?;
    println!("Exported to {}", out.display());
    Ok(())
}

fn percent_encode_query(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            let _ = std::fmt::Write::write_fmt(&mut out, format_args!("{b:02X}"));
        }
    }
    out
}
