use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum FileKind {
    // Source & Schema languages
    Rust,
    TypeScript,
    Tsx,
    JavaScript,
    Python,
    Sql,
    Go,
    Java,
    Kotlin,
    CSharp,
    Php,
    Ruby,
    C,
    Cpp,
    OpenApi,
    Protobuf,
    // Manifest & Pass-2 config files
    CargoToml,
    PackageJson,
    PyprojectToml,
    TsConfig,
    JsConfig,
    PnpmWorkspace,
    GoMod,
    GoWork,
    PomXml,
    Gradle,
    Csproj,
    Sln,
    DirectoryPackagesProps,
    ComposerJson,
    Gemfile,
    Gemspec,
    CMakeLists,
    CompileCommands,
}

impl FileKind {
    pub const fn language_tag(self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::TypeScript => "typescript",
            Self::Tsx => "tsx",
            Self::JavaScript => "javascript",
            Self::Python => "python",
            Self::Sql => "sql",
            Self::Go => "go",
            Self::Java => "java",
            Self::Kotlin => "kotlin",
            Self::CSharp => "csharp",
            Self::Php => "php",
            Self::Ruby => "ruby",
            Self::C => "c",
            Self::Cpp => "cpp",
            Self::OpenApi => "openapi",
            Self::Protobuf => "protobuf",
            Self::CargoToml | Self::PyprojectToml => "toml",
            Self::PackageJson
            | Self::TsConfig
            | Self::JsConfig
            | Self::ComposerJson
            | Self::CompileCommands => "json",
            Self::PnpmWorkspace => "yaml",
            Self::GoMod | Self::GoWork => "gomod",
            Self::PomXml | Self::Csproj | Self::DirectoryPackagesProps => "xml",
            Self::Gradle => "gradle",
            Self::Sln => "sln",
            Self::Gemfile | Self::Gemspec => "ruby",
            Self::CMakeLists => "cmake",
        }
    }

    pub const fn language_family(self) -> &'static str {
        match self {
            Self::Rust | Self::CargoToml => "rust",
            Self::TypeScript
            | Self::Tsx
            | Self::JavaScript
            | Self::PackageJson
            | Self::TsConfig
            | Self::JsConfig
            | Self::PnpmWorkspace => "ts_js",
            Self::Python | Self::PyprojectToml => "python",
            Self::Sql => "sql",
            Self::Go | Self::GoMod | Self::GoWork => "go",
            Self::Java | Self::Kotlin | Self::PomXml | Self::Gradle => "jvm",
            Self::CSharp | Self::Csproj | Self::Sln | Self::DirectoryPackagesProps => "csharp",
            Self::Php | Self::ComposerJson => "php",
            Self::Ruby | Self::Gemfile | Self::Gemspec => "ruby",
            Self::C | Self::Cpp | Self::CMakeLists | Self::CompileCommands => "c_cpp",
            Self::OpenApi => "openapi",
            Self::Protobuf => "protobuf",
        }
    }

    pub const fn is_config_or_manifest(self) -> bool {
        matches!(
            self,
            Self::CargoToml
                | Self::PackageJson
                | Self::PyprojectToml
                | Self::TsConfig
                | Self::JsConfig
                | Self::PnpmWorkspace
                | Self::GoMod
                | Self::GoWork
                | Self::PomXml
                | Self::Gradle
                | Self::Csproj
                | Self::Sln
                | Self::DirectoryPackagesProps
                | Self::ComposerJson
                | Self::Gemfile
                | Self::Gemspec
                | Self::CMakeLists
                | Self::CompileCommands
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum EntityKind {
    Module,
    TypeDefinition,
    Callable,
    Endpoint,
    DataStore,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Visibility {
    Public,
    Private,
}

impl Visibility {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::Private => "private",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ResolutionConfidence {
    Heuristic,
    Resolved,
}

impl ResolutionConfidence {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Resolved => "resolved",
            Self::Heuristic => "heuristic",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum InheritanceKind {
    Implements,
    Extends,
}

impl InheritanceKind {
    pub const fn relation_kind(self) -> &'static str {
        match self {
            Self::Implements => "implements",
            Self::Extends => "extends",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RawInheritance {
    pub child_qname: String,
    pub target_name: String,
    pub kind: InheritanceKind,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RawReExport {
    pub source_module_spec: String,
    pub relative_level: usize,
    pub exported_symbol: Option<String>,
    pub alias: Option<String>,
    pub is_wildcard: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawImport {
    /// Raw module specifier (e.g. `crate::ledger`, `./tax`, `pricing`, `@prisma/client`).
    pub module_spec: String,
    /// Relative dot level for Python (`from .pricing` -> 1, `from ..db` -> 2, `0` otherwise).
    pub relative_level: usize,
    /// Imported symbol within that module (`Some("record_entry")`, `Some("*")` for wildcard, `None` for module itself).
    pub imported_symbol: Option<String>,
    /// Local identifier bound in the file scope.
    pub local_alias: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RawReference {
    /// Unqualified function/macro call: `record_entry(...)`
    DirectCall { name: String },
    /// Qualified or receiver call: `ledger::record_entry(...)`, `notifier.dispatch_alert(...)`, `this.helper(...)`
    MemberCall {
        base: String,
        member: String,
        is_static_path: bool,
    },
    /// Qualified type reference: `sqlx::PgPool`
    QualifiedTypeRef { base: String, member: String },
    /// Type reference or constructor: `PgPool`, `new PrismaClient()`, `FastAPI()`
    SymbolRef { name: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RoleSignal {
    HttpEndpoint,
    MessagingPublishCall,
    MessagingConsumeCall,
    ConsumerDecorator,
    EmbeddedSqlQuery,
    CustomRepository,
    CustomEventPublisher,
    CustomEventConsumer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ContractPolarity {
    /// Exposes a contract (HTTP server Endpoint, RPC handler, SQL DDL DataStore).
    Provider,
    /// Consumes a contract (HTTP client call, RPC client call, event subscriber, SQL SELECT).
    Consumer,
    /// Produces into a contract (event publisher, SQL INSERT/UPDATE/DELETE).
    Producer,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ContractRecord {
    pub key: String,
    pub polarity: ContractPolarity,
    pub http_method: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TsConfigInfo {
    pub base_url: Option<String>,
    pub paths: BTreeMap<String, Vec<String>>,
    pub extends: Option<String>,
    pub references: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RouterMount {
    pub router_ident: String,
    pub prefix: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedEntity {
    pub qualified_name: String,
    pub short_name: String,
    pub enclosing_type: Option<String>,
    pub kind: EntityKind,
    pub visibility: Visibility,
    pub signature: String,
    pub body_digest: String,
    pub start_line: u32,
    pub end_line: u32,
    pub doc_summary: Option<String>,
    pub references: Vec<RawReference>,
    pub local_var_types: Vec<(String, String)>,
    pub role_signals: Vec<RoleSignal>,
    pub contracts: Vec<ContractRecord>,
    pub inheritances: Vec<RawInheritance>,
    pub is_test_entity: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ManifestInfo {
    pub ecosystem: String,
    pub package_name: Option<String>,
    pub external_packages: Vec<String>,
    pub exports: BTreeMap<String, Vec<String>>,
    pub workspace_globs: Vec<String>,
    pub workspace_dirs: Vec<String>,
    pub replace_directives: BTreeMap<String, String>,
    pub root_namespace: Option<String>,
    pub project_refs: Vec<String>,
    pub psr4_autoload: BTreeMap<String, Vec<String>>,
    pub include_paths: Vec<String>,
    pub source_roots: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedFile {
    pub repo_rel_path: String,
    pub kind: FileKind,
    pub has_parse_error: bool,
    pub is_test_file: bool,
    pub module_signature: String,
    pub module_body_digest: String,
    pub module_doc_summary: Option<String>,
    pub line_count: u32,
    pub imports: Vec<RawImport>,
    pub re_exports: Vec<RawReExport>,
    pub inheritances: Vec<RawInheritance>,
    pub top_level_references: Vec<RawReference>,
    pub entities: Vec<ExtractedEntity>,
    pub manifest: Option<ManifestInfo>,
    pub ts_config: Option<TsConfigInfo>,
    pub python_all: Option<Vec<String>>,
    pub router_mounts: Vec<RouterMount>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ExternalSymbolRecord {
    pub ecosystem: String,
    pub package: String,
    pub symbol: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedRelation {
    pub source_iri: String,
    pub kind: &'static str,
    pub target_iri: String,
    pub confidence: ResolutionConfidence,
}
