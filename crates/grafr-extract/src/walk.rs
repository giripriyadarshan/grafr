use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use grafr_core::config::GrafrConfig;
use ignore::WalkBuilder;

use crate::model::FileKind;

#[derive(Debug, Clone)]
pub struct DiscoveredFile {
    pub repo_rel_path: String,
    pub abs_path: PathBuf,
    pub kind: FileKind,
}

const BUILTIN_EXCLUDED_DIRS: &[&str] = &[
    ".git",
    ".grafr",
    "target",
    "node_modules",
    ".venv",
    "venv",
    "__pycache__",
    ".mypy_cache",
    ".pytest_cache",
    ".ruff_cache",
    ".next",
    ".turbo",
    "vendor",
];

pub fn discover_worktree_files(worktree_root: &Path, config: &GrafrConfig) -> Vec<DiscoveredFile> {
    let excluded_names: BTreeSet<String> = BUILTIN_EXCLUDED_DIRS
        .iter()
        .map(|s| (*s).to_string())
        .chain(
            config
                .project
                .exclude
                .iter()
                .map(|s| s.trim_matches('/').to_string()),
        )
        .collect();

    let enabled_langs: BTreeSet<String> = config
        .project
        .languages
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .collect();

    let root_owned = worktree_root.to_path_buf();
    let mut builder = WalkBuilder::new(worktree_root);
    builder
        .hidden(true)
        .git_ignore(true)
        .git_global(false)
        .git_exclude(true)
        .follow_links(false)
        .filter_entry(move |entry| {
            if entry.path() == root_owned {
                return true;
            }
            let Some(name) = entry.file_name().to_str() else {
                return false;
            };
            !(entry.file_type().is_some_and(|ft| ft.is_dir())
                && (name.starts_with('.') || excluded_names.contains(name)))
        });

    let mut files = Vec::new();
    for entry in builder.build().flatten() {
        if !entry.file_type().is_some_and(|ft| ft.is_file()) {
            continue;
        }
        let abs_path = entry.into_path();
        let Ok(rel) = abs_path.strip_prefix(worktree_root) else {
            continue;
        };
        let repo_rel_path = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        if repo_rel_path.is_empty() {
            continue;
        }

        let Some(kind) = classify_file(&abs_path, &enabled_langs) else {
            continue;
        };

        files.push(DiscoveredFile {
            repo_rel_path,
            abs_path,
            kind,
        });
    }

    files.sort_by(|a, b| a.repo_rel_path.cmp(&b.repo_rel_path));
    files
}

fn classify_file(path: &Path, enabled_langs: &BTreeSet<String>) -> Option<FileKind> {
    let file_name = path.file_name()?.to_str()?;
    match file_name {
        "Cargo.toml" if enabled_langs.is_empty() || enabled_langs.contains("rust") => {
            return Some(FileKind::CargoToml);
        }
        "package.json"
            if enabled_langs.is_empty()
                || enabled_langs.contains("typescript")
                || enabled_langs.contains("javascript") =>
        {
            return Some(FileKind::PackageJson);
        }
        "pyproject.toml" if enabled_langs.is_empty() || enabled_langs.contains("python") => {
            return Some(FileKind::PyprojectToml);
        }
        _ => {}
    }

    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "rs" if enabled_langs.is_empty() || enabled_langs.contains("rust") => Some(FileKind::Rust),
        "ts" if enabled_langs.is_empty() || enabled_langs.contains("typescript") => {
            Some(FileKind::TypeScript)
        }
        "tsx" if enabled_langs.is_empty() || enabled_langs.contains("typescript") => {
            Some(FileKind::Tsx)
        }
        "js" | "jsx" | "mjs" | "cjs"
            if enabled_langs.is_empty()
                || enabled_langs.contains("javascript")
                || enabled_langs.contains("typescript") =>
        {
            Some(FileKind::JavaScript)
        }
        "py" if enabled_langs.is_empty() || enabled_langs.contains("python") => {
            Some(FileKind::Python)
        }
        "sql" if enabled_langs.is_empty() || enabled_langs.contains("sql") => Some(FileKind::Sql),
        _ => None,
    }
}
