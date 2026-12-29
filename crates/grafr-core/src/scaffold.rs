//! Worktree discovery and `.grafr/` canonical Governance & RDF artifact scaffolding.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use oxrdf::{Literal, NamedNode, Triple};
use thiserror::Error;

use crate::config::{ConfigError, GrafrConfig};
use crate::iri::{
    GR_NAMESPACE, OWL_NAMESPACE, RDF_TYPE_IRI, RDFS_NAMESPACE, SHACL_NAMESPACE, SKOS_NAMESPACE,
    XSD_NAMESPACE, canonical_prefixes, gr_node,
};
use crate::rdf::{
    RdfError, atomic_write_str, serialize_canonical_trig, serialize_canonical_turtle,
};

const GRAFR_GITIGNORE_CONTENTS: &str = "/db/\n/daemon.json\n/daemon.sock\n/daemon.lock\n";

pub const GRAFR_MERGE_DRIVER_ID: &str = "grafr-rdf";
pub const GRAFR_MERGE_DRIVER_NAME: &str = "Grafr 3-way RDF semantic merge driver";
pub const PLAN_DRAFT_REL_PATH: &str = grafr_kernel::governance::PLAN_DRAFT_REL_PATH;

/// Returns `<worktree_root>/.grafr/plan-draft.trig` for Change Plan draft staging.
pub fn plan_draft_path(worktree_root: &Path) -> PathBuf {
    worktree_root.join(PLAN_DRAFT_REL_PATH)
}

const REQUIRED_GITATTRIBUTES_RULES: [(&str, &str); 4] = [
    (".grafr/*.ttl", "merge=grafr-rdf"),
    (".grafr/**/*.ttl", "merge=grafr-rdf"),
    (".grafr/*.trig", "merge=grafr-rdf"),
    (".grafr/**/*.trig", "merge=grafr-rdf"),
];

#[derive(Debug, Error)]
pub enum ScaffoldError {
    #[error("not inside a Git repository or worktree (no .git found above '{0}')")]
    NotAGitRepository(String),

    #[error("I/O error while scaffolding .grafr/: {0}")]
    Io(#[from] std::io::Error),

    #[error("failed configuring Git merge driver in repository config: {0}")]
    GitConfig(String),

    #[error(transparent)]
    Config(#[from] ConfigError),

    #[error(transparent)]
    Rdf(#[from] RdfError),
}

/// Summary of `.grafr/` canonical artifacts initialized in a worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScaffoldReport {
    pub worktree_root: PathBuf,
    pub grafr_dir: PathBuf,
}

/// Walks upward from `start_dir` to locate the enclosing Git repository or linked worktree root.
///
/// Handles both primary repositories (`.git/` directory) and linked `git worktree` checkouts
/// (`.git` regular file pointing to `gitdir: ...`), returning the exact per-worktree root.
pub fn find_worktree_root(start_dir: &Path) -> Result<PathBuf, ScaffoldError> {
    let canonical = fs::canonicalize(start_dir).unwrap_or_else(|_| start_dir.to_path_buf());
    let mut current: Option<&Path> = Some(canonical.as_path());
    while let Some(dir) = current {
        if dir.join(".git").exists() {
            return Ok(dir.to_path_buf());
        }
        current = dir.parent();
    }
    Err(ScaffoldError::NotAGitRepository(
        start_dir.display().to_string(),
    ))
}

/// Scaffolds `.grafr/` canonical artifacts inside `worktree_root` idempotently.
///
/// Writes:
/// - `.grafr/.gitignore` (ignoring `db/`, `daemon.json`, `daemon.sock`, `daemon.lock`)
/// - `.grafr/config.toml` (if absent)
/// - `.grafr/ontology.ttl` (closed OWL/RDFS structural & architectural metamodel)
/// - `.grafr/vocabulary.ttl` (if absent: empty SKOS Domain Concept vocabulary)
/// - `.grafr/desired.trig` (if absent: empty Change Plan)
/// - `.grafr/shapes/architecture.shacl.ttl` (if absent: starter zero-blank-node SHACL invariants)
/// - `.grafr/semantic/` directory
/// - `.grafr/queries/` directory
pub fn scaffold_worktree(worktree_root: &Path) -> Result<ScaffoldReport, ScaffoldError> {
    if !worktree_root.join(".git").exists() {
        return Err(ScaffoldError::NotAGitRepository(
            worktree_root.display().to_string(),
        ));
    }

    let grafr_dir = worktree_root.join(".grafr");
    let shapes_dir = grafr_dir.join("shapes");
    let semantic_dir = grafr_dir.join("semantic");
    let queries_dir = grafr_dir.join("queries");
    fs::create_dir_all(&shapes_dir)?;
    fs::create_dir_all(&semantic_dir)?;
    fs::create_dir_all(&queries_dir)?;

    atomic_write_str(&grafr_dir.join(".gitignore"), GRAFR_GITIGNORE_CONTENTS)?;

    let config_path = grafr_dir.join("config.toml");
    if !config_path.exists() {
        GrafrConfig::default().write_atomic(&config_path)?;
    } else {
        // Validate existing config has no embedded secrets.
        let _ = GrafrConfig::load(&config_path)?;
    }

    let prefixes = canonical_prefixes();

    // Closed structural Ontology (`urn:grafr:graph:ontology` -> `.grafr/ontology.ttl`).
    let ontology_path = grafr_dir.join("ontology.ttl");
    if !ontology_path.exists() {
        let ontology_ttl = serialize_canonical_turtle(&base_ontology_triples(), &prefixes)?;
        atomic_write_str(&ontology_path, &ontology_ttl)?;
    }

    // Empty SKOS Domain Concept vocabulary (`urn:grafr:graph:vocabulary` -> `.grafr/vocabulary.ttl`).
    let vocabulary_path = grafr_dir.join("vocabulary.ttl");
    if !vocabulary_path.exists() {
        let vocab_ttl = serialize_canonical_turtle(&[], &prefixes)?;
        atomic_write_str(&vocabulary_path, &vocab_ttl)?;
    }

    // Empty ephemeral Change Plan (`urn:grafr:graph:desired` -> `.grafr/desired.trig`).
    let desired_path = grafr_dir.join("desired.trig");
    if !desired_path.exists() {
        let desired_trig = serialize_canonical_trig(&[], &prefixes)?;
        atomic_write_str(&desired_path, &desired_trig)?;
    }

    // Starter zero-blank-node SHACL Architectural Invariants (`.grafr/shapes/architecture.shacl.ttl`).
    let starter_shapes_path = shapes_dir.join("architecture.shacl.ttl");
    if !starter_shapes_path.exists() {
        let shapes_ttl = serialize_canonical_turtle(&starter_shacl_triples(), &prefixes)?;
        atomic_write_str(&starter_shapes_path, &shapes_ttl)?;
    }

    ensure_gitattributes(worktree_root)?;
    configure_git_merge_driver(worktree_root, None)?;

    Ok(ScaffoldReport {
        worktree_root: worktree_root.to_path_buf(),
        grafr_dir,
    })
}

/// Ensures `<worktree_root>/.gitattributes` declares `merge=grafr-rdf` for Grafr's tracked
/// Turtle (`.grafr/*.ttl`, `.grafr/**/*.ttl`) and TriG (`.grafr/*.trig`, `.grafr/**/*.trig`)
/// artifacts without overwriting or duplicating existing repository attributes.
pub fn ensure_gitattributes(worktree_root: &Path) -> Result<(), ScaffoldError> {
    let gitattributes_path = worktree_root.join(".gitattributes");
    let existing = if gitattributes_path.is_file() {
        fs::read_to_string(&gitattributes_path)?
    } else {
        String::new()
    };

    let mut missing_lines = Vec::new();
    for (pattern, attr) in REQUIRED_GITATTRIBUTES_RULES {
        let already_present = existing.lines().any(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                return false;
            }
            let mut parts = trimmed.split_whitespace();
            let Some(first) = parts.next() else {
                return false;
            };
            first == pattern && parts.any(|token| token == attr)
        });
        if !already_present {
            missing_lines.push(format!("{pattern} {attr}"));
        }
    }

    if missing_lines.is_empty() && gitattributes_path.is_file() {
        return Ok(());
    }

    let mut updated = existing;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    for line in missing_lines {
        updated.push_str(&line);
        updated.push('\n');
    }

    atomic_write_str(&gitattributes_path, &updated)?;
    Ok(())
}

/// Ensures `[merge "grafr-rdf"]` is configured in the worktree's local `.git/config`,
/// wiring it automatically when unset (e.g., on a fresh clone) without overwriting an
/// existing configuration.
pub fn ensure_git_merge_driver_configured(worktree_root: &Path) -> Result<(), ScaffoldError> {
    if !worktree_root.join(".git").exists() {
        return Err(ScaffoldError::NotAGitRepository(
            worktree_root.display().to_string(),
        ));
    }
    let driver_key = format!("merge.{GRAFR_MERGE_DRIVER_ID}.driver");
    let output = Command::new("git")
        .current_dir(worktree_root)
        .args(["config", "--local", "--get", &driver_key])
        .output()?;
    if output.status.success() && !String::from_utf8_lossy(&output.stdout).trim().is_empty() {
        return Ok(());
    }
    configure_git_merge_driver(worktree_root, None)
}

/// Registers `[merge "grafr-rdf"]` in the repository's local `.git/config` so `git merge`
/// invokes `grafr merge-driver %O %A %B %P` seamlessly in both installed and test environments.
pub fn configure_git_merge_driver(
    worktree_root: &Path,
    explicit_program: Option<&Path>,
) -> Result<(), ScaffoldError> {
    let program = match explicit_program {
        Some(path) => format_sh_program(path),
        None => resolve_default_driver_program(),
    };
    let driver_cmd = format!("{program} merge-driver %O %A %B %P");

    let name_key = format!("merge.{GRAFR_MERGE_DRIVER_ID}.name");
    let driver_key = format!("merge.{GRAFR_MERGE_DRIVER_ID}.driver");

    for (key, val) in [
        (name_key.as_str(), GRAFR_MERGE_DRIVER_NAME),
        (driver_key.as_str(), driver_cmd.as_str()),
    ] {
        let output = Command::new("git")
            .current_dir(worktree_root)
            .args(["config", "--local", key, val])
            .output()?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(ScaffoldError::GitConfig(format!(
                "`git config --local {key}` exited with {}: {}",
                output.status,
                stderr.trim()
            )));
        }
    }
    Ok(())
}

fn resolve_default_driver_program() -> String {
    if let Ok(exe) = std::env::current_exe() {
        let is_grafr_bin = exe
            .file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|stem| stem.eq_ignore_ascii_case("grafr"));
        if is_grafr_bin && exe.is_file() {
            if !is_cargo_target_binary(&exe) && matches_grafr_on_path(&exe) {
                return "grafr".to_string();
            }
            return format_sh_program(&exe);
        }

        // Support direct library calls from Cargo integration/unit test binaries (`target/<profile>/deps/*`).
        if let Some(deps_dir) = exe.parent() {
            let bin_name = format!("grafr{}", std::env::consts::EXE_SUFFIX);
            if let Some(candidate) = deps_dir.parent().map(|dir| dir.join(&bin_name))
                && candidate.is_file()
            {
                return format_sh_program(&candidate);
            }
            let sibling = deps_dir.join(&bin_name);
            if sibling.is_file() {
                return format_sh_program(&sibling);
            }
        }
    }

    if let Some(env_bin) = std::env::var_os("CARGO_BIN_EXE_grafr") {
        let path = PathBuf::from(env_bin);
        if path.is_file() {
            return format_sh_program(&path);
        }
    }

    "grafr".to_string()
}

fn is_cargo_target_binary(exe: &Path) -> bool {
    let parent_name = exe
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str());
    if parent_name == Some("deps") {
        return true;
    }
    if exe
        .ancestors()
        .any(|dir| dir.join("CACHEDIR.TAG").is_file() || dir.join(".rustc_info.json").is_file())
    {
        return true;
    }
    let grandparent_name = exe
        .parent()
        .and_then(|p| p.parent())
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str());
    grandparent_name == Some("target") && matches!(parent_name, Some("debug" | "release" | "dist"))
}

fn matches_grafr_on_path(exe: &Path) -> bool {
    let Some(on_path) = find_grafr_on_path() else {
        return false;
    };
    if exe == on_path {
        return true;
    }
    match (fs::canonicalize(exe), fs::canonicalize(&on_path)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn find_grafr_on_path() -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    let bin_name = format!("grafr{}", std::env::consts::EXE_SUFFIX);
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(&bin_name);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path)
        .map(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0))
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable_file(path: &Path) -> bool {
    path.is_file()
}

fn format_sh_program(path: &Path) -> String {
    let normalized = path.to_string_lossy().replace('\\', "/");
    let is_bare_safe = !normalized.is_empty()
        && normalized
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/' | b':'));
    if is_bare_safe {
        normalized
    } else {
        format!("'{}'", normalized.replace('\'', "'\\''"))
    }
}

/// Returns the closed OWL/RDFS structural and architectural metamodel triples for `ontology.ttl`.
pub fn base_ontology_triples() -> Vec<Triple> {
    let rdf_type = NamedNode::new_unchecked(RDF_TYPE_IRI);
    let owl_class = NamedNode::new(format!("{OWL_NAMESPACE}Class")).expect("owl:Class");
    let owl_thing = NamedNode::new(format!("{OWL_NAMESPACE}Thing")).expect("owl:Thing");
    let owl_obj_prop =
        NamedNode::new(format!("{OWL_NAMESPACE}ObjectProperty")).expect("owl:ObjectProperty");
    let owl_data_prop =
        NamedNode::new(format!("{OWL_NAMESPACE}DatatypeProperty")).expect("owl:DatatypeProperty");
    let rdfs_sub_class =
        NamedNode::new(format!("{RDFS_NAMESPACE}subClassOf")).expect("rdfs:subClassOf");
    let rdfs_domain = NamedNode::new(format!("{RDFS_NAMESPACE}domain")).expect("rdfs:domain");
    let rdfs_range = NamedNode::new(format!("{RDFS_NAMESPACE}range")).expect("rdfs:range");
    let skos_concept = NamedNode::new(format!("{SKOS_NAMESPACE}Concept")).expect("skos:Concept");
    let xsd_string = NamedNode::new(format!("{XSD_NAMESPACE}string")).expect("xsd:string");
    let xsd_boolean = NamedNode::new(format!("{XSD_NAMESPACE}boolean")).expect("xsd:boolean");
    let xsd_integer = NamedNode::new(format!("{XSD_NAMESPACE}integer")).expect("xsd:integer");

    let mut t = Vec::new();
    let mut push_node = |s: NamedNode, p: &NamedNode, o: NamedNode| {
        t.push(Triple::new(s, p.clone(), o));
    };

    // Tier 1: Code Entities & External Symbols
    let code_entity = gr_node("CodeEntity");
    let module = gr_node("Module");
    let type_def = gr_node("TypeDefinition");
    let callable = gr_node("Callable");
    let endpoint = gr_node("Endpoint");
    let data_store = gr_node("DataStore");
    let external_sym = gr_node("ExternalSymbol");

    push_node(code_entity.clone(), &rdf_type, owl_class.clone());
    push_node(module.clone(), &rdf_type, owl_class.clone());
    push_node(module.clone(), &rdfs_sub_class, code_entity.clone());
    push_node(type_def.clone(), &rdf_type, owl_class.clone());
    push_node(type_def, &rdfs_sub_class, code_entity.clone());
    push_node(callable.clone(), &rdf_type, owl_class.clone());
    push_node(callable.clone(), &rdfs_sub_class, code_entity.clone());
    push_node(endpoint.clone(), &rdf_type, owl_class.clone());
    push_node(endpoint, &rdfs_sub_class, callable.clone());
    push_node(data_store.clone(), &rdf_type, owl_class.clone());
    push_node(data_store, &rdfs_sub_class, code_entity.clone());
    push_node(external_sym, &rdf_type, owl_class.clone());

    let has_parse_error = gr_node("hasParseError");
    push_node(has_parse_error.clone(), &rdf_type, owl_data_prop.clone());
    push_node(has_parse_error.clone(), &rdfs_domain, module.clone());
    push_node(has_parse_error, &rdfs_range, xsd_boolean.clone());

    let is_test_entity = gr_node("isTestEntity");
    push_node(is_test_entity.clone(), &rdf_type, owl_data_prop.clone());
    push_node(is_test_entity.clone(), &rdfs_domain, code_entity.clone());
    push_node(is_test_entity, &rdfs_range, xsd_boolean.clone());

    for prop_name in [
        "repoPath",
        "qualifiedName",
        "language",
        "signature",
        "bodyDigest",
        "visibility",
        "contractKey",
        "ecosystem",
        "packageName",
        "docSummary",
    ] {
        let prop = gr_node(prop_name);
        push_node(prop.clone(), &rdf_type, owl_data_prop.clone());
        push_node(prop, &rdfs_range, xsd_string.clone());
    }

    for prop_name in ["startLine", "endLine"] {
        let prop = gr_node(prop_name);
        push_node(prop.clone(), &rdf_type, owl_data_prop.clone());
        push_node(prop, &rdfs_range, xsd_integer.clone());
    }

    // Tier 2: Materialized Architectural Roles
    let arch_role = gr_node("ArchitecturalRole");
    push_node(arch_role.clone(), &rdf_type, owl_class.clone());
    for role_name in [
        "HttpHandler",
        "Repository",
        "EventPublisher",
        "EventConsumer",
    ] {
        push_node(gr_node(role_name), &rdf_type, arch_role.clone());
    }
    let has_role = gr_node("hasRole");
    push_node(has_role.clone(), &rdf_type, owl_obj_prop.clone());
    push_node(has_role.clone(), &rdfs_domain, code_entity.clone());
    push_node(has_role, &rdfs_range, arch_role);

    // Structural & Cross-Boundary Relations
    let defines = gr_node("defines");
    push_node(defines.clone(), &rdf_type, owl_obj_prop.clone());
    push_node(defines.clone(), &rdfs_domain, module);
    push_node(defines, &rdfs_range, code_entity.clone());

    let structural_rel = gr_node("StructuralRelation");
    push_node(structural_rel.clone(), &rdf_type, owl_class.clone());

    for rel_prop in ["relationSource", "relationTarget"] {
        let prop = gr_node(rel_prop);
        push_node(prop.clone(), &rdf_type, owl_obj_prop.clone());
        push_node(prop, &rdfs_domain, structural_rel.clone());
    }
    let rel_kind = gr_node("relationKind");
    push_node(rel_kind.clone(), &rdf_type, owl_data_prop.clone());
    push_node(rel_kind.clone(), &rdfs_domain, structural_rel);
    push_node(rel_kind, &rdfs_range, xsd_string.clone());

    let calls = gr_node("calls");
    push_node(calls.clone(), &rdf_type, owl_obj_prop.clone());
    push_node(calls, &rdfs_domain, callable);

    push_node(gr_node("dependsOn"), &rdf_type, owl_obj_prop.clone());
    push_node(gr_node("communicatesVia"), &rdf_type, owl_obj_prop.clone());

    // Additive v0.3.0 structural & directional contract predicates
    for rel_name in [
        "implements",
        "extends",
        "readsFrom",
        "writesTo",
        "callsEndpoint",
        "publishesTo",
        "subscribesTo",
    ] {
        let prop = gr_node(rel_name);
        push_node(prop.clone(), &rdf_type, owl_obj_prop.clone());
        push_node(prop.clone(), &rdfs_domain, code_entity.clone());
        push_node(prop, &rdfs_range, owl_thing.clone());
    }

    let verifies = gr_node("verifies");
    push_node(verifies.clone(), &rdf_type, owl_obj_prop.clone());
    push_node(verifies.clone(), &rdfs_domain, code_entity.clone());
    push_node(verifies, &rdfs_range, code_entity.clone());

    let res_conf = gr_node("resolutionConfidence");
    push_node(res_conf.clone(), &rdf_type, owl_data_prop.clone());
    push_node(res_conf, &rdfs_range, xsd_string.clone());

    // Tier 3: First-Class RDF 1.1 Semantic Bindings (Zero Blank Nodes)
    let sem_binding = gr_node("SemanticBinding");
    push_node(sem_binding.clone(), &rdf_type, owl_class.clone());

    let subj_entity = gr_node("subjectEntity");
    push_node(subj_entity.clone(), &rdf_type, owl_obj_prop.clone());
    push_node(subj_entity.clone(), &rdfs_domain, sem_binding.clone());
    push_node(subj_entity, &rdfs_range, code_entity.clone());

    let bound_concept = gr_node("boundConcept");
    push_node(bound_concept.clone(), &rdf_type, owl_obj_prop.clone());
    push_node(bound_concept.clone(), &rdfs_domain, sem_binding);
    push_node(bound_concept, &rdfs_range, skos_concept.clone());

    let impl_concept = gr_node("implementsConcept");
    push_node(impl_concept.clone(), &rdf_type, owl_obj_prop.clone());
    push_node(impl_concept.clone(), &rdfs_domain, code_entity.clone());
    push_node(impl_concept, &rdfs_range, skos_concept);

    for str_prop in ["interfaceFingerprint", "curationState", "driftState"] {
        let prop = gr_node(str_prop);
        push_node(prop.clone(), &rdf_type, owl_data_prop.clone());
        push_node(prop, &rdfs_range, xsd_string.clone());
    }

    // Ephemeral Change Plan Operations (`urn:grafr:graph:desired`)
    let change_op = gr_node("ChangeOperation");
    push_node(change_op.clone(), &rdf_type, owl_class.clone());

    let require_entity = gr_node("RequireEntity");
    push_node(require_entity.clone(), &rdf_type, owl_class.clone());
    push_node(require_entity.clone(), &rdfs_sub_class, change_op.clone());

    for op_subclass in [
        "RequireRelation",
        "ForbidRelation",
        "IntentSpec",
        "ScopeFence",
        "RequireContract",
        "ForbidEntity",
        "FreezeInterface",
        "AcceptanceCriterion",
        "RequireTest",
    ] {
        let cls = gr_node(op_subclass);
        push_node(cls.clone(), &rdf_type, owl_class.clone());
        push_node(cls, &rdfs_sub_class, change_op.clone());
    }

    let intent_prompt = gr_node("intentPrompt");
    push_node(intent_prompt.clone(), &rdf_type, owl_data_prop.clone());
    push_node(intent_prompt, &rdfs_range, xsd_string.clone());

    let entity_kind = gr_node("entityKind");
    push_node(entity_kind.clone(), &rdf_type, owl_data_prop.clone());
    push_node(entity_kind, &rdfs_range, xsd_string.clone());

    for plan_str_prop in [
        "allowedPathPrefix",
        "frozenPathPrefix",
        "requiredContractKey",
        "contractPolarity",
        "expectedFingerprint",
        "requiredTestTarget",
        "requiredTestCommand",
    ] {
        let prop = gr_node(plan_str_prop);
        push_node(prop.clone(), &rdf_type, owl_data_prop.clone());
        push_node(prop, &rdfs_range, xsd_string.clone());
    }

    let require_sem_binding = gr_node("requireSemanticBinding");
    push_node(require_sem_binding.clone(), &rdf_type, owl_data_prop);
    push_node(require_sem_binding, &rdfs_range, xsd_boolean);

    let linked_intent = gr_node("linkedIntent");
    push_node(linked_intent.clone(), &rdf_type, owl_obj_prop.clone());
    push_node(linked_intent.clone(), &rdfs_domain, change_op);
    push_node(linked_intent, &rdfs_range, gr_node("IntentSpec"));

    let target_entity = gr_node("targetEntity");
    push_node(target_entity, &rdf_type, owl_obj_prop.clone());

    let realized_by = gr_node("realizedBy");
    push_node(realized_by.clone(), &rdf_type, owl_obj_prop);
    push_node(realized_by.clone(), &rdfs_domain, require_entity);
    push_node(realized_by, &rdfs_range, code_entity);

    t
}

/// Returns starter zero-blank-node SHACL shapes for `.grafr/shapes/architecture.shacl.ttl`.
///
/// Every `sh:PrefixDeclaration` and `sh:PropertyShape` uses an explicit `gr:*` IRI
/// rather than anonymous `[ ... ]` or `( ... )` blank nodes.
pub fn starter_shacl_triples() -> Vec<Triple> {
    let rdf_type = NamedNode::new_unchecked(RDF_TYPE_IRI);
    let sh = |local: &str| NamedNode::new(format!("{SHACL_NAMESPACE}{local}")).expect("sh:* IRI");
    let xsd_integer = NamedNode::new(format!("{XSD_NAMESPACE}integer")).expect("xsd:integer");
    let xsd_any_uri = NamedNode::new(format!("{XSD_NAMESPACE}anyURI")).expect("xsd:anyURI");

    let prefixes_decl = gr_node("PrefixesDecl");
    let prefix_gr = gr_node("PrefixGr");
    let binding_shape = gr_node("SemanticBindingIntegrityShape");
    let subject_prop_shape = gr_node("SemanticBindingSubjectPropertyShape");
    let concept_prop_shape = gr_node("SemanticBindingConceptPropertyShape");

    vec![
        // Explicit SHACL-SPARQL prefix declaration (reusable across template rules)
        Triple::new(
            prefixes_decl.clone(),
            rdf_type.clone(),
            sh("PrefixDeclaration"),
        ),
        Triple::new(prefixes_decl, sh("declare"), prefix_gr.clone()),
        Triple::new(prefix_gr.clone(), rdf_type.clone(), sh("PrefixDeclaration")),
        Triple::new(
            prefix_gr.clone(),
            sh("prefix"),
            Literal::new_simple_literal("gr"),
        ),
        Triple::new(
            prefix_gr,
            sh("namespace"),
            Literal::new_typed_literal(GR_NAMESPACE, xsd_any_uri),
        ),
        // Foundational SemanticBinding structural invariant (zero blank nodes)
        Triple::new(binding_shape.clone(), rdf_type.clone(), sh("NodeShape")),
        Triple::new(
            binding_shape.clone(),
            sh("targetClass"),
            gr_node("SemanticBinding"),
        ),
        Triple::new(
            binding_shape.clone(),
            sh("property"),
            subject_prop_shape.clone(),
        ),
        Triple::new(binding_shape, sh("property"), concept_prop_shape.clone()),
        Triple::new(
            subject_prop_shape.clone(),
            rdf_type.clone(),
            sh("PropertyShape"),
        ),
        Triple::new(
            subject_prop_shape.clone(),
            sh("path"),
            gr_node("subjectEntity"),
        ),
        Triple::new(
            subject_prop_shape,
            sh("minCount"),
            Literal::new_typed_literal("1", xsd_integer.clone()),
        ),
        Triple::new(concept_prop_shape.clone(), rdf_type, sh("PropertyShape")),
        Triple::new(
            concept_prop_shape.clone(),
            sh("path"),
            gr_node("boundConcept"),
        ),
        Triple::new(
            concept_prop_shape,
            sh("minCount"),
            Literal::new_typed_literal("1", xsd_integer),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rdf::{parse_canonical_turtle, validate_triple_no_blank_nodes};

    #[test]
    fn base_ontology_v03_roundtrips_canonically_with_zero_blank_nodes() {
        let triples = base_ontology_triples();
        for triple in &triples {
            validate_triple_no_blank_nodes(triple, "base_ontology_triples")
                .expect("zero blank nodes in ontology");
        }

        let prefixes = canonical_prefixes();
        let ttl =
            serialize_canonical_turtle(&triples, &prefixes).expect("serialize canonical ontology");
        assert!(
            !ttl.contains("_:") && !ttl.contains("[]"),
            "serialized ontology must contain zero blank nodes"
        );

        let parsed =
            parse_canonical_turtle(&ttl, "ontology.ttl").expect("parse canonical ontology");
        let reserialized =
            serialize_canonical_turtle(&parsed, &prefixes).expect("re-serialize ontology");
        assert_eq!(ttl, reserialized);

        for required_local in [
            "implements",
            "extends",
            "readsFrom",
            "writesTo",
            "callsEndpoint",
            "publishesTo",
            "subscribesTo",
            "verifies",
            "isTestEntity",
            "ScopeFence",
            "RequireContract",
            "ForbidEntity",
            "FreezeInterface",
            "AcceptanceCriterion",
            "RequireTest",
            "allowedPathPrefix",
            "frozenPathPrefix",
            "requiredContractKey",
            "contractPolarity",
            "expectedFingerprint",
            "requiredTestTarget",
            "requiredTestCommand",
            "linkedIntent",
            "requireSemanticBinding",
        ] {
            let expected = gr_node(required_local);
            assert!(
                parsed
                    .iter()
                    .any(|t| matches!(&t.subject, oxrdf::NamedOrBlankNode::NamedNode(n) if n == &expected)),
                "missing v0.3.0 ontology term gr:{required_local}"
            );
        }
    }

    #[test]
    fn plan_draft_path_resolves_inside_dot_grafr() {
        let root = Path::new("/tmp/sample-repo");
        assert_eq!(PLAN_DRAFT_REL_PATH, ".grafr/plan-draft.trig");
        assert_eq!(
            plan_draft_path(root),
            PathBuf::from("/tmp/sample-repo/.grafr/plan-draft.trig")
        );
    }
}
