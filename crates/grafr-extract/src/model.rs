use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum FileKind {
    Rust,
    TypeScript,
    Tsx,
    JavaScript,
    Python,
    Sql,
    CargoToml,
    PackageJson,
    PyprojectToml,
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
            Self::CargoToml => "toml",
            Self::PackageJson => "json",
            Self::PyprojectToml => "toml",
        }
    }

    pub const fn language_family(self) -> &'static str {
        match self {
            Self::Rust | Self::CargoToml => "rust",
            Self::TypeScript | Self::Tsx | Self::JavaScript | Self::PackageJson => "ts_js",
            Self::Python | Self::PyprojectToml => "python",
            Self::Sql => "sql",
        }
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
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ManifestInfo {
    pub ecosystem: String,
    pub package_name: Option<String>,
    pub external_packages: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedFile {
    pub repo_rel_path: String,
    pub kind: FileKind,
    pub has_parse_error: bool,
    pub module_signature: String,
    pub module_body_digest: String,
    pub module_doc_summary: Option<String>,
    pub line_count: u32,
    pub imports: Vec<RawImport>,
    pub entities: Vec<ExtractedEntity>,
    pub manifest: Option<ManifestInfo>,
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
