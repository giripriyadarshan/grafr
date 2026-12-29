use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::Path;
use std::sync::OnceLock;

use tree_sitter::{Language, Node, Query, QueryCursor, StreamingIterator};

use crate::ExtractError;
use crate::model::{EntityKind, ExtractedEntity, FileKind, RoleSignal};

const RUST_SCM: &str = include_str!("../../queries/rust.scm");
const TYPESCRIPT_SCM: &str = include_str!("../../queries/typescript.scm");
const JAVASCRIPT_SCM: &str = include_str!("../../queries/javascript.scm");
const PYTHON_SCM: &str = include_str!("../../queries/python.scm");
const SQL_SCM: &str = include_str!("../../queries/sql.scm");

pub fn bundled_rust_query() -> &'static Query {
    static QUERY: OnceLock<Query> = OnceLock::new();
    QUERY.get_or_init(|| {
        let lang: Language = tree_sitter_rust::LANGUAGE.into();
        Query::new(&lang, RUST_SCM).expect("valid bundled queries/rust.scm")
    })
}

pub fn bundled_typescript_query(kind: FileKind) -> &'static Query {
    static TS_QUERY: OnceLock<Query> = OnceLock::new();
    static TSX_QUERY: OnceLock<Query> = OnceLock::new();
    static JS_QUERY: OnceLock<Query> = OnceLock::new();

    match kind {
        FileKind::Tsx => TSX_QUERY.get_or_init(|| {
            let lang: Language = tree_sitter_typescript::LANGUAGE_TSX.into();
            Query::new(&lang, TYPESCRIPT_SCM).expect("valid bundled queries/typescript.scm for TSX")
        }),
        FileKind::JavaScript => JS_QUERY.get_or_init(|| {
            let lang: Language = tree_sitter_javascript::LANGUAGE.into();
            Query::new(&lang, JAVASCRIPT_SCM).expect("valid bundled queries/javascript.scm")
        }),
        _ => TS_QUERY.get_or_init(|| {
            let lang: Language = tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into();
            Query::new(&lang, TYPESCRIPT_SCM)
                .expect("valid bundled queries/typescript.scm for TypeScript")
        }),
    }
}

pub fn bundled_python_query() -> &'static Query {
    static QUERY: OnceLock<Query> = OnceLock::new();
    QUERY.get_or_init(|| {
        let lang: Language = tree_sitter_python::LANGUAGE.into();
        Query::new(&lang, PYTHON_SCM).expect("valid bundled queries/python.scm")
    })
}

pub fn bundled_sql_query() -> &'static Query {
    static QUERY: OnceLock<Query> = OnceLock::new();
    QUERY.get_or_init(|| {
        let lang: Language = tree_sitter_sequel::LANGUAGE.into();
        Query::new(&lang, SQL_SCM).expect("valid bundled queries/sql.scm")
    })
}

/// A single capture recorded from running a compiled `tree-sitter` `.scm` query.
#[derive(Debug, Clone)]
pub struct BundledQueryCapture<'q, 'tree> {
    pub tag: &'q str,
    pub start_byte: usize,
    pub end_byte: usize,
    pub node: Node<'tree>,
}

/// A matched declaration/import pattern from a bundled `.scm` query together with its
/// primary captured AST node and any nested field sub-captures (e.g. `@fn_name`, `@type_name`).
#[derive(Debug, Clone)]
pub struct BundledQueryMatch<'q, 'tree> {
    pub tag: &'q str,
    pub start_byte: usize,
    pub end_byte: usize,
    pub node: Node<'tree>,
    pub sub_captures: Vec<(&'q str, Node<'tree>)>,
}

impl<'q, 'tree> BundledQueryMatch<'q, 'tree> {
    pub fn sub_capture(&self, tag: &str) -> Option<Node<'tree>> {
        self.sub_captures
            .iter()
            .find(|(t, _)| *t == tag)
            .map(|(_, node)| *node)
    }
}

/// Index of captured declaration/import AST nodes and byte spans produced by a `StreamingIterator`
/// pass over a bundled `.scm` query.
#[derive(Debug, Default)]
pub struct BundledQueryIndex<'q, 'tree> {
    captures: Vec<BundledQueryCapture<'q, 'tree>>,
    matches: Vec<BundledQueryMatch<'q, 'tree>>,
    by_node_id: HashMap<usize, usize>,
}

impl<'q, 'tree> BundledQueryIndex<'q, 'tree> {
    pub fn capture_count(&self) -> usize {
        self.captures.len()
    }

    pub fn captures(&self) -> &[BundledQueryCapture<'q, 'tree>] {
        &self.captures
    }

    pub fn matches(&self) -> &[BundledQueryMatch<'q, 'tree>] {
        &self.matches
    }

    pub fn match_for_node(&self, node: Node<'_>) -> Option<&BundledQueryMatch<'q, 'tree>> {
        self.by_node_id
            .get(&node.id())
            .and_then(|&idx| self.matches.get(idx))
    }

    pub fn matches_for_span(
        &self,
        start_byte: usize,
        end_byte: usize,
    ) -> impl Iterator<Item = &BundledQueryMatch<'q, 'tree>> {
        self.matches
            .iter()
            .filter(move |m| m.start_byte == start_byte && m.end_byte == end_byte)
    }

    pub fn captures_with_tag<'a>(
        &'a self,
        tag: &'a str,
    ) -> impl Iterator<Item = &'a BundledQueryCapture<'q, 'tree>> + 'a {
        self.captures.iter().filter(move |c| c.tag == tag)
    }

    pub fn matches_with_tag<'a>(
        &'a self,
        tag: &'a str,
    ) -> impl Iterator<Item = &'a BundledQueryMatch<'q, 'tree>> + 'a {
        self.matches.iter().filter(move |m| m.tag == tag)
    }
}

/// Executes a compiled `.scm` `Query` over `root` via `StreamingIterator`, collecting all
/// captured declaration/import node byte spans and capture tags into a `BundledQueryIndex`.
pub fn collect_bundled_query_index<'q, 'tree>(
    query: &'q Query,
    root: Node<'tree>,
    source: &str,
) -> BundledQueryIndex<'q, 'tree> {
    let capture_names = query.capture_names();
    let mut cursor = QueryCursor::new();
    let mut matches = cursor.matches(query, root, source.as_bytes());
    let mut index = BundledQueryIndex::default();

    while let Some(m) = matches.next() {
        let caps = m.captures();
        if caps.is_empty() {
            continue;
        }

        // Record every capture and choose the outermost enclosing capture in the match
        // (breaking equal-span ties in favor of the trailing outer pattern capture).
        let mut primary_pos = 0usize;
        let mut primary_len = 0usize;
        for (pos, cap) in caps.iter().enumerate() {
            let tag = capture_names[cap.index as usize];
            let start_byte = cap.node.start_byte();
            let end_byte = cap.node.end_byte();
            let len = end_byte.saturating_sub(start_byte);
            if pos == 0 || len >= primary_len {
                primary_len = len;
                primary_pos = pos;
            }
            index.captures.push(BundledQueryCapture {
                tag,
                start_byte,
                end_byte,
                node: cap.node,
            });
        }

        let primary_cap = caps[primary_pos];
        let primary_tag = capture_names[primary_cap.index as usize];
        let primary_node = primary_cap.node;
        let start_byte = primary_node.start_byte();
        let end_byte = primary_node.end_byte();
        let mut sub_captures = Vec::with_capacity(caps.len().saturating_sub(1));
        for (pos, cap) in caps.iter().enumerate() {
            if pos != primary_pos {
                sub_captures.push((capture_names[cap.index as usize], cap.node));
            }
        }

        let match_idx = index.matches.len();
        index
            .by_node_id
            .entry(primary_node.id())
            .or_insert(match_idx);
        index.matches.push(BundledQueryMatch {
            tag: primary_tag,
            start_byte,
            end_byte,
            node: primary_node,
            sub_captures,
        });
    }

    index
}

/// Executes a compiled `OnceLock<Query>` over `root` via `StreamingIterator`, returning the
/// count of structural captures matched.
pub fn run_bundled_query(query: &Query, root: Node<'_>, source: &str) -> usize {
    collect_bundled_query_index(query, root, source).capture_count()
}

#[derive(Debug, Default)]
pub struct CustomScmQueries {
    by_tag: BTreeMap<String, Vec<Query>>,
    pub digest: String,
}

impl CustomScmQueries {
    pub fn queries_for(&self, kind: FileKind) -> &[Query] {
        let tag = kind.language_tag();
        if let Some(list) = self.by_tag.get(tag) {
            return list;
        }
        if kind == FileKind::Tsx
            && let Some(list) = self.by_tag.get("typescript")
        {
            return list;
        }
        &[]
    }
}

/// Loads optional `.grafr/queries/*.scm` query overrides from `worktree_root` and compiles them
/// once per index pass against their corresponding `tree-sitter` grammar.
pub fn load_custom_scm_queries(worktree_root: &Path) -> Result<CustomScmQueries, ExtractError> {
    let queries_dir = worktree_root.join(".grafr/queries");
    if !queries_dir.is_dir() {
        return Ok(CustomScmQueries::default());
    }

    let mut scm_files: Vec<_> = fs::read_dir(&queries_dir)?
        .filter_map(|e| e.ok().map(|entry| entry.path()))
        .filter(|p| p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("scm"))
        .collect();
    scm_files.sort();
    if scm_files.is_empty() {
        return Ok(CustomScmQueries::default());
    }

    let mut by_tag: BTreeMap<String, Vec<Query>> = BTreeMap::new();
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"grafr:custom-scm:v1\0");

    for path in scm_files {
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let raw = fs::read_to_string(&path)?;
        if raw.trim().is_empty() {
            continue;
        }
        hasher.update(stem.as_bytes());
        hasher.update(b"\0");
        hasher.update(raw.as_bytes());
        hasher.update(b"\0");

        let tag_and_lang: Option<(&str, Language)> = match stem.as_str() {
            "rust" => Some(("rust", tree_sitter_rust::LANGUAGE.into())),
            "typescript" => Some((
                "typescript",
                tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            )),
            "tsx" => Some(("tsx", tree_sitter_typescript::LANGUAGE_TSX.into())),
            "javascript" => Some(("javascript", tree_sitter_javascript::LANGUAGE.into())),
            "python" => Some(("python", tree_sitter_python::LANGUAGE.into())),
            "sql" => Some(("sql", tree_sitter_sequel::LANGUAGE.into())),
            "go" => Some(("go", tree_sitter_go::LANGUAGE.into())),
            "java" => Some(("java", tree_sitter_java::LANGUAGE.into())),
            "kotlin" => Some(("kotlin", tree_sitter_kotlin_ng::LANGUAGE.into())),
            "csharp" | "c_sharp" => Some(("csharp", tree_sitter_c_sharp::LANGUAGE.into())),
            "php" => Some(("php", tree_sitter_php::LANGUAGE_PHP.into())),
            "ruby" => Some(("ruby", tree_sitter_ruby::LANGUAGE.into())),
            "c" => Some(("c", tree_sitter_c::LANGUAGE.into())),
            "cpp" => Some(("cpp", tree_sitter_cpp::LANGUAGE.into())),
            "protobuf" | "proto" => Some(("protobuf", tree_sitter_proto::LANGUAGE.into())),
            _ => None,
        };
        let Some((tag, lang)) = tag_and_lang else {
            continue;
        };

        let compiled = Query::new(&lang, &raw).map_err(|err| {
            ExtractError::Query(format!(
                "invalid custom .scm query '{}': {err}",
                path.display()
            ))
        })?;
        by_tag.entry(tag.to_string()).or_default().push(compiled);
    }

    Ok(CustomScmQueries {
        by_tag,
        digest: hasher.finalize().to_hex()[..32].to_string(),
    })
}

/// Applies optional `.grafr/queries/<lang>.scm` overrides (`@role.http_handler`,
/// `@role.repository`, `@role.event_publisher`, `@role.event_consumer`, `@entity.endpoint`) to
/// matching extracted entities by AST byte-span containment.
pub fn apply_custom_scm_queries(
    queries: &[Query],
    root: Node<'_>,
    source: &str,
    entity_spans: &[(usize, usize)],
    entities: &mut [ExtractedEntity],
) {
    if queries.is_empty() || entities.is_empty() {
        return;
    }

    for query in queries {
        let capture_names = query.capture_names();
        let mut cursor = QueryCursor::new();
        let mut matches = cursor.matches(query, root, source.as_bytes());
        while let Some(m) = matches.next() {
            for cap in m.captures() {
                let cap_name = capture_names[cap.index as usize];
                let (signal, promote_endpoint) = match cap_name {
                    "role.http_handler" => (Some(RoleSignal::HttpEndpoint), false),
                    "role.repository" => (Some(RoleSignal::CustomRepository), false),
                    "role.event_publisher" => (Some(RoleSignal::CustomEventPublisher), false),
                    "role.event_consumer" => (Some(RoleSignal::CustomEventConsumer), false),
                    "entity.endpoint" => (Some(RoleSignal::HttpEndpoint), true),
                    _ => continue,
                };

                let cap_start = cap.node.start_byte();
                let cap_end = cap.node.end_byte();

                // Match the narrowest entity enclosing the capture node, or the narrowest
                // entity enclosed by a wrapper/attribute capture node.
                let target_idx = entity_spans
                    .iter()
                    .enumerate()
                    .filter(|(_, (s, e))| *s <= cap_start && cap_end <= *e)
                    .min_by_key(|(_, (s, e))| e - s)
                    .map(|(idx, _)| idx)
                    .or_else(|| {
                        entity_spans
                            .iter()
                            .enumerate()
                            .filter(|(_, (s, e))| cap_start <= *s && *e <= cap_end)
                            .min_by_key(|(_, (s, e))| e - s)
                            .map(|(idx, _)| idx)
                    });

                if let Some(idx) = target_idx {
                    if promote_endpoint {
                        entities[idx].kind = EntityKind::Endpoint;
                    }
                    if let Some(sig) = signal
                        && !entities[idx].role_signals.contains(&sig)
                    {
                        entities[idx].role_signals.push(sig);
                    }
                }
            }
        }
    }
}
