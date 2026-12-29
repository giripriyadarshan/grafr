use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use grafr_core::config::GrafrConfig;
use grafr_core::iri::normalize_repo_path;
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

/// Canonical test/fixture/mock/benchmark/example path classifier shared across `grafr-extract`,
/// `grafr-semantic`, and `grafr-server`.
pub fn is_test_or_fixture_path(repo_path: &str) -> bool {
    let norm = normalize_repo_path(repo_path);
    let segments: Vec<&str> = norm.split('/').filter(|s| !s.is_empty()).collect();
    if segments.iter().any(|seg| {
        let lower = seg.to_ascii_lowercase();
        matches!(
            lower.as_str(),
            "tests"
                | "test"
                | "__tests__"
                | "fixtures"
                | "fixture"
                | "testdata"
                | "benches"
                | "examples"
                | "mocks"
                | "__mocks__"
                | "spec"
        ) || lower.ends_with(".tests")
            || lower.ends_with(".test")
    }) {
        return true;
    }

    let Some(file_name) = segments.last().copied() else {
        return false;
    };
    let lower = file_name.to_ascii_lowercase();

    lower.ends_with("_test.rs")
        || lower.ends_with("_test.py")
        || (lower.starts_with("test_") && lower.ends_with(".py"))
        || lower.ends_with(".test.ts")
        || lower.ends_with(".test.tsx")
        || lower.ends_with(".test.js")
        || lower.ends_with(".test.jsx")
        || lower.ends_with(".test.mjs")
        || lower.ends_with(".test.cjs")
        || lower.ends_with(".spec.ts")
        || lower.ends_with(".spec.tsx")
        || lower.ends_with(".spec.js")
        || lower.ends_with(".spec.jsx")
        || lower.ends_with(".spec.mjs")
        || lower.ends_with(".spec.cjs")
        || lower.starts_with("test-setup.")
        || lower.ends_with("_test.go")
        || file_name.ends_with("Test.java")
        || file_name.ends_with("Tests.java")
        || lower.ends_with("_test.java")
        || file_name.ends_with("Test.kt")
        || file_name.ends_with("Tests.kt")
        || file_name.ends_with("Spec.kt")
        || lower.ends_with("_test.kt")
        || file_name.ends_with("Tests.cs")
        || file_name.ends_with("Test.cs")
        || lower.ends_with("_test.cs")
        || file_name.ends_with("Test.php")
        || file_name.ends_with("Tests.php")
        || lower.ends_with("_test.php")
        || lower.ends_with("_spec.rb")
        || lower.ends_with("_test.rb")
        || lower.ends_with("_test.c")
        || lower.ends_with("_test.cpp")
        || lower.ends_with("_test.cc")
        || lower.ends_with("_test.cxx")
}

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
    let lang_enabled = |name: &str| enabled_langs.is_empty() || enabled_langs.contains(name);
    let ts_js_enabled = lang_enabled("typescript") || lang_enabled("javascript");
    let jvm_enabled = lang_enabled("java") || lang_enabled("kotlin");
    let csharp_enabled = lang_enabled("csharp") || lang_enabled("c#");
    let c_enabled = lang_enabled("c");
    let cpp_enabled = lang_enabled("cpp") || lang_enabled("c++");
    let c_cpp_enabled = c_enabled || cpp_enabled;

    // Classify manifest, Pass-2 config, and excluded lockfile filenames strictly BEFORE
    // extension classification or content-based OpenAPI sniffing on `.yaml`/`.yml`/`.json`.
    match file_name {
        "Cargo.toml" if lang_enabled("rust") => {
            return Some(FileKind::CargoToml);
        }
        "package.json" if ts_js_enabled => {
            return Some(FileKind::PackageJson);
        }
        "package-lock.json" => {
            return None;
        }
        "tsconfig.json" if ts_js_enabled => {
            return Some(FileKind::TsConfig);
        }
        "jsconfig.json" if ts_js_enabled => {
            return Some(FileKind::JsConfig);
        }
        "pnpm-workspace.yaml" if ts_js_enabled => {
            return Some(FileKind::PnpmWorkspace);
        }
        "pyproject.toml" if lang_enabled("python") => {
            return Some(FileKind::PyprojectToml);
        }
        "go.mod" if lang_enabled("go") => {
            return Some(FileKind::GoMod);
        }
        "go.work" if lang_enabled("go") => {
            return Some(FileKind::GoWork);
        }
        "pom.xml" if jvm_enabled => {
            return Some(FileKind::PomXml);
        }
        "build.gradle" | "settings.gradle" | "build.gradle.kts" | "settings.gradle.kts"
            if jvm_enabled =>
        {
            return Some(FileKind::Gradle);
        }
        "Directory.Packages.props" if csharp_enabled => {
            return Some(FileKind::DirectoryPackagesProps);
        }
        "composer.json" if lang_enabled("php") => {
            return Some(FileKind::ComposerJson);
        }
        "Gemfile" if lang_enabled("ruby") => {
            return Some(FileKind::Gemfile);
        }
        "CMakeLists.txt" if c_cpp_enabled => {
            return Some(FileKind::CMakeLists);
        }
        "compile_commands.json" if c_cpp_enabled => {
            return Some(FileKind::CompileCommands);
        }
        _ if ts_js_enabled
            && file_name.starts_with("tsconfig.")
            && file_name.ends_with(".json") =>
        {
            return Some(FileKind::TsConfig);
        }
        _ if ts_js_enabled
            && file_name.starts_with("jsconfig.")
            && file_name.ends_with(".json") =>
        {
            return Some(FileKind::JsConfig);
        }
        _ if csharp_enabled && file_name.ends_with(".csproj") => {
            return Some(FileKind::Csproj);
        }
        _ if csharp_enabled && file_name.ends_with(".sln") => {
            return Some(FileKind::Sln);
        }
        _ if lang_enabled("ruby") && file_name.ends_with(".gemspec") => {
            return Some(FileKind::Gemspec);
        }
        _ => {}
    }

    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "rs" if lang_enabled("rust") => Some(FileKind::Rust),
        "ts" if lang_enabled("typescript") => Some(FileKind::TypeScript),
        "tsx" if lang_enabled("typescript") => Some(FileKind::Tsx),
        "js" | "jsx" | "mjs" | "cjs" if ts_js_enabled => Some(FileKind::JavaScript),
        "py" if lang_enabled("python") => Some(FileKind::Python),
        "sql" if lang_enabled("sql") => Some(FileKind::Sql),
        "go" if lang_enabled("go") => Some(FileKind::Go),
        "java" if lang_enabled("java") => Some(FileKind::Java),
        "kt" | "kts" if lang_enabled("kotlin") => Some(FileKind::Kotlin),
        "cs" if csharp_enabled => Some(FileKind::CSharp),
        "php" if lang_enabled("php") => Some(FileKind::Php),
        "rb" if lang_enabled("ruby") => Some(FileKind::Ruby),
        "c" if c_enabled => Some(FileKind::C),
        "h" if c_enabled => Some(FileKind::C),
        "h" if cpp_enabled => Some(FileKind::Cpp),
        "cc" | "cpp" | "cxx" | "hh" | "hpp" | "hxx" if cpp_enabled => Some(FileKind::Cpp),
        "proto" if lang_enabled("protobuf") => Some(FileKind::Protobuf),
        "yaml" | "yml" | "json" if lang_enabled("openapi") => {
            let Ok(content) = std::fs::read_to_string(path) else {
                return None;
            };
            crate::languages::openapi::is_openapi_document(path, &content)
                .then_some(FileKind::OpenApi)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_or_fixture_path_covers_polyglot_and_wave3_patterns() {
        assert!(is_test_or_fixture_path("tests/billing_test.rs"));
        assert!(is_test_or_fixture_path("src/foo_test.rs"));
        assert!(is_test_or_fixture_path("web/app.test.tsx"));
        assert!(is_test_or_fixture_path("web/app.spec.mjs"));
        assert!(is_test_or_fixture_path("worker/test_reconcile.py"));
        assert!(is_test_or_fixture_path("pkg/service_test.go"));
        assert!(is_test_or_fixture_path("src/test/java/OrderService.java"));
        assert!(is_test_or_fixture_path("app/OrderServiceTest.java"));
        assert!(is_test_or_fixture_path("tests/OrderTests.cs"));
        assert!(is_test_or_fixture_path("tests/OrderTest.php"));
        assert!(is_test_or_fixture_path("spec/order_spec.rb"));
        assert!(is_test_or_fixture_path("test/order_test.rb"));
        assert!(is_test_or_fixture_path("cpp/order_test.cpp"));
        assert!(is_test_or_fixture_path("cpp/order_test.cc"));

        assert!(!is_test_or_fixture_path("src/billing.rs"));
        assert!(!is_test_or_fixture_path("src/attest.java"));
        assert!(!is_test_or_fixture_path("app/api/orders/route.ts"));
    }
}
