use std::path::PathBuf;

use anyhow::Context;
use clap::{Args, Subcommand};
use grafr_core::scaffold::find_worktree_root;
use grafr_verify::shapes::{
    ForbiddenDependencyTarget, ShapeTemplate, install_shape_template, list_worktree_shapes,
};

#[derive(Debug, Args)]
pub struct ShapesArgs {
    #[command(subcommand)]
    pub action: ShapesAction,
}

#[derive(Debug, Subcommand)]
pub enum ShapesAction {
    /// List active SHACL Architectural Invariant files/shapes and available built-in templates
    List {
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,

        /// Optional repository/worktree directory (defaults to current working directory)
        #[arg(long)]
        path: Option<PathBuf>,
    },

    /// Add a built-in zero-blank-identifier SHACL Architectural Invariant template to `.grafr/shapes/`
    AddTemplate {
        #[command(subcommand)]
        template: TemplateSubcommand,
    },
}

#[derive(Debug, Subcommand)]
pub enum TemplateSubcommand {
    /// Forbid circular module dependencies (`$this gr:dependsOn+ $this`)
    #[command(visible_aliases = ["forbid-circular-modules", "circular-modules"])]
    NoCircularModules {
        /// Target shape file inside `.grafr/shapes/` (defaults to `architecture.shacl.ttl`)
        #[arg(long)]
        file: Option<String>,

        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,

        /// Optional repository/worktree directory (defaults to current working directory)
        #[arg(long)]
        path: Option<PathBuf>,
    },

    /// Forbid dependencies from Layer/Module prefix A to Layer/Module prefix B or External Symbol package X
    #[command(visible_aliases = ["forbid-layer-dependency", "layer-boundary"])]
    ForbidDependency {
        /// Source Layer or Module repository-relative path prefix (e.g. `src/domain`)
        #[arg(long, alias = "from-prefix")]
        from: String,

        /// Forbidden target Layer or Module repository-relative path prefix (e.g. `src/infra`)
        #[arg(long, alias = "to-prefix", conflicts_with = "to_external")]
        to: Option<String>,

        /// Forbidden target External Symbol package (e.g. `sqlx` or `cargo:sqlx` or `@prisma/client`)
        #[arg(long, visible_aliases = ["to-package", "external-package"], conflicts_with = "to")]
        to_external: Option<String>,

        /// Target shape file inside `.grafr/shapes/` (defaults to `architecture.shacl.ttl`)
        #[arg(long)]
        file: Option<String>,

        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,

        /// Optional repository/worktree directory (defaults to current working directory)
        #[arg(long)]
        path: Option<PathBuf>,
    },

    /// Require every public `gr:Endpoint` to have a `Curated` `Domain Concept` `Semantic Binding`
    #[command(visible_aliases = [
        "require-endpoint-domain-concept",
        "endpoint-curated-concept",
        "public-endpoints-curated"
    ])]
    RequireEndpointConcept {
        /// Target shape file inside `.grafr/shapes/` (defaults to `architecture.shacl.ttl`)
        #[arg(long)]
        file: Option<String>,

        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,

        /// Optional repository/worktree directory (defaults to current working directory)
        #[arg(long)]
        path: Option<PathBuf>,
    },
}

pub fn run(args: ShapesArgs) -> anyhow::Result<()> {
    match args.action {
        ShapesAction::List { json, path } => {
            let worktree = resolve_worktree(path)?;
            let report = list_worktree_shapes(&worktree)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!("Active SHACL shape files ({}):", report.files.len());
                for f in &report.files {
                    println!(
                        "  - {} ({} triples, {} NodeShape(s))",
                        f.relative_path,
                        f.triple_count,
                        f.node_shapes.len()
                    );
                    for s in &f.node_shapes {
                        println!("      * {s}");
                    }
                }
                println!("Built-in templates:");
                for t in &report.builtin_templates {
                    println!("  - {}: {}", t.id, t.summary);
                }
            }
            Ok(())
        }
        ShapesAction::AddTemplate { template } => match template {
            TemplateSubcommand::NoCircularModules { file, json, path } => {
                let worktree = resolve_worktree(path)?;
                let installed = install_shape_template(
                    &worktree,
                    &ShapeTemplate::NoCircularModules,
                    file.as_deref(),
                )?;
                print_installed(&installed, json)
            }
            TemplateSubcommand::ForbidDependency {
                from,
                to,
                to_external,
                file,
                json,
                path,
            } => {
                let target = match (to, to_external) {
                    (Some(prefix_b), None) => ForbiddenDependencyTarget::ModulePrefix(prefix_b),
                    (None, Some(pkg_x)) => ForbiddenDependencyTarget::ExternalPackage(pkg_x),
                    _ => {
                        anyhow::bail!(
                            "specify exactly one of `--to <LAYER_OR_MODULE_PREFIX>` or `--to-external <PACKAGE>`"
                        );
                    }
                };
                let worktree = resolve_worktree(path)?;
                let installed = install_shape_template(
                    &worktree,
                    &ShapeTemplate::ForbidLayerDependency {
                        from_prefix: from,
                        target,
                    },
                    file.as_deref(),
                )?;
                print_installed(&installed, json)
            }
            TemplateSubcommand::RequireEndpointConcept { file, json, path } => {
                let worktree = resolve_worktree(path)?;
                let installed = install_shape_template(
                    &worktree,
                    &ShapeTemplate::RequirePublicEndpointCuratedConcept,
                    file.as_deref(),
                )?;
                print_installed(&installed, json)
            }
        },
    }
}

fn resolve_worktree(path: Option<PathBuf>) -> anyhow::Result<PathBuf> {
    let start_dir = match path {
        Some(p) => p,
        None => std::env::current_dir().context("determine current working directory")?,
    };
    Ok(find_worktree_root(&start_dir)?)
}

fn print_installed(
    installed: &grafr_verify::shapes::InstalledShapeReport,
    json: bool,
) -> anyhow::Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(installed)?);
    } else {
        println!(
            "Installed SHACL Architectural Invariant {} into {} ({} triples)",
            installed.shape_iri,
            installed.file_path.display(),
            installed.total_triples
        );
    }
    Ok(())
}
