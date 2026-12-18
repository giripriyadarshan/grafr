//! Built-in zero-blank-identifier SHACL Architectural Invariant shape templates and listing.

use std::fs;
use std::path::{Path, PathBuf};

use grafr_core::iri::{
    GR_NAMESPACE, RDF_TYPE_IRI, SHACL_NAMESPACE, SKOS_NAMESPACE, XSD_NAMESPACE, canonical_prefixes,
    external_symbol_iri, gr_node, normalize_repo_path,
};
use grafr_core::rdf::{atomic_write_str, parse_canonical_turtle, serialize_canonical_turtle};
use oxrdf::{Literal, NamedNode, NamedOrBlankNode, Term, Triple};
use serde::{Deserialize, Serialize};

use crate::report::VerifyError;

pub const DEFAULT_SHAPES_FILENAME: &str = "architecture.shacl.ttl";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "target", rename_all = "snake_case")]
pub enum ForbiddenDependencyTarget {
    ModulePrefix(String),
    ExternalPackage(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "template", rename_all = "snake_case")]
pub enum ShapeTemplate {
    NoCircularModules,
    ForbidLayerDependency {
        from_prefix: String,
        target: ForbiddenDependencyTarget,
    },
    RequirePublicEndpointCuratedConcept,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledShapeReport {
    pub shape_iri: String,
    pub file_path: PathBuf,
    pub total_triples: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShapeFileSummary {
    pub relative_path: String,
    pub node_shapes: Vec<String>,
    pub triple_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuiltinTemplateDescriptor {
    pub id: String,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShapesListReport {
    pub files: Vec<ShapeFileSummary>,
    pub builtin_templates: Vec<BuiltinTemplateDescriptor>,
}

pub fn builtin_template_descriptors() -> Vec<BuiltinTemplateDescriptor> {
    vec![
        BuiltinTemplateDescriptor {
            id: "no-circular-modules".to_string(),
            summary: "Forbid circular module dependencies across Resolved Structural Relations"
                .to_string(),
        },
        BuiltinTemplateDescriptor {
            id: "forbid-dependency".to_string(),
            summary: "Forbid dependencies from Layer/Module prefix A to Layer/Module prefix B or External Symbol package X"
                .to_string(),
        },
        BuiltinTemplateDescriptor {
            id: "require-endpoint-concept".to_string(),
            summary: "Require every public gr:Endpoint to have a Curated Domain Concept Semantic Binding"
                .to_string(),
        },
    ]
}

/// Generates deterministic, zero-blank-identifier SHACL triples and primary `sh:NodeShape` IRI
/// for a built-in Architectural Invariant template.
pub fn generate_template_triples(
    template: &ShapeTemplate,
) -> Result<(String, Vec<Triple>), VerifyError> {
    let rdf_type = NamedNode::new_unchecked(RDF_TYPE_IRI);
    let sh = |local: &str| NamedNode::new(format!("{SHACL_NAMESPACE}{local}")).expect("sh:* IRI");
    let xsd_any_uri = NamedNode::new(format!("{XSD_NAMESPACE}anyURI")).expect("xsd:anyURI");

    let prefixes_decl = gr_node("PrefixesDecl");
    let prefix_gr = gr_node("PrefixGr");

    let mut triples = vec![
        Triple::new(
            prefixes_decl.clone(),
            rdf_type.clone(),
            sh("PrefixDeclaration"),
        ),
        Triple::new(prefixes_decl.clone(), sh("declare"), prefix_gr.clone()),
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
    ];

    match template {
        ShapeTemplate::NoCircularModules => {
            let shape = gr_node("NoCircularModulesShape");
            let constraint = gr_node("NoCircularModulesConstraint");
            let select_query = "\
PREFIX gr: <https://grafr.dev/ontology/core#>
SELECT DISTINCT $this
WHERE {
    $this gr:dependsOn+ $this .
}";
            triples.extend([
                Triple::new(shape.clone(), rdf_type.clone(), sh("NodeShape")),
                Triple::new(shape.clone(), sh("targetClass"), gr_node("Module")),
                Triple::new(shape.clone(), sh("sparql"), constraint.clone()),
                Triple::new(constraint.clone(), rdf_type, sh("SPARQLConstraint")),
                Triple::new(
                    constraint.clone(),
                    sh("message"),
                    Literal::new_simple_literal("Circular module dependency detected"),
                ),
                Triple::new(constraint.clone(), sh("prefixes"), prefixes_decl),
                Triple::new(
                    constraint,
                    sh("select"),
                    Literal::new_simple_literal(select_query),
                ),
            ]);
            Ok((shape.as_str().to_string(), triples))
        }
        ShapeTemplate::ForbidLayerDependency {
            from_prefix,
            target,
        } => {
            let from_norm = normalize_repo_path(from_prefix.trim());
            if from_norm.is_empty() {
                return Err(VerifyError::InvalidTemplate(
                    "source layer/module prefix (`--from`) must not be empty".to_string(),
                ));
            }

            let (target_kind_key, target_label, target_filter) = match target {
                ForbiddenDependencyTarget::ModulePrefix(to_prefix) => {
                    let to_norm = normalize_repo_path(to_prefix.trim());
                    if to_norm.is_empty() {
                        return Err(VerifyError::InvalidTemplate(
                            "target layer/module prefix (`--to`) must not be empty".to_string(),
                        ));
                    }
                    let esc = escape_sparql_str(&to_norm);
                    let filter = format!(
                        "(STR(?target) = \"urn:grafr:entity:{esc}\" || STRSTARTS(STR(?target), \"urn:grafr:entity:{esc}/\") || STRSTARTS(STR(?target), \"urn:grafr:entity:{esc}#\"))"
                    );
                    (
                        format!("module:{to_norm}"),
                        format!("layer/module '{to_norm}'"),
                        filter,
                    )
                }
                ForbiddenDependencyTarget::ExternalPackage(pkg_raw) => {
                    let trimmed = pkg_raw
                        .trim()
                        .trim_start_matches("urn:grafr:ext:")
                        .trim_end_matches('#');
                    if trimmed.is_empty() {
                        return Err(VerifyError::InvalidTemplate(
                            "target external package (`--to-external`) must not be empty"
                                .to_string(),
                        ));
                    }
                    if let Some((eco, pkg)) = trimmed.split_once(':') {
                        if eco.trim().is_empty() || pkg.trim().is_empty() {
                            return Err(VerifyError::InvalidTemplate(format!(
                                "invalid ecosystem:package specifier '{trimmed}'"
                            )));
                        }
                        let base_iri = external_symbol_iri(eco, pkg, None);
                        let esc = escape_sparql_str(base_iri.as_str());
                        let filter = format!(
                            "(STR(?target) = \"{esc}\" || STRSTARTS(STR(?target), \"{esc}#\") || STRSTARTS(STR(?target), \"{esc}/\"))"
                        );
                        (
                            format!("ext:{eco}:{pkg}"),
                            format!("external package '{eco}:{pkg}'"),
                            filter,
                        )
                    } else {
                        let sample_iri = external_symbol_iri("any", trimmed, None);
                        let encoded_pkg = sample_iri
                            .as_str()
                            .strip_prefix("urn:grafr:ext:any:")
                            .unwrap_or(trimmed);
                        let esc = escape_sparql_str(encoded_pkg);
                        let filter = format!(
                            "(STRSTARTS(STR(?target), \"urn:grafr:ext:\") && (STRENDS(STRBEFORE(CONCAT(STR(?target), \"#\"), \"#\"), \":{esc}\") || CONTAINS(STRBEFORE(CONCAT(STR(?target), \"#\"), \"#\"), \":{esc}/\")))"
                        );
                        (
                            format!("ext:*:{encoded_pkg}"),
                            format!("external package '{trimmed}'"),
                            filter,
                        )
                    }
                }
            };

            let slug_stem = deterministic_rule_stem(&from_norm, &target_kind_key);
            let shape = gr_node(&format!("ForbidDependency_{slug_stem}_Shape"));
            let constraint = gr_node(&format!("ForbidDependency_{slug_stem}_Constraint"));

            let from_esc = escape_sparql_str(&from_norm);
            let select_query = format!(
                "\
PREFIX gr: <https://grafr.dev/ontology/core#>
SELECT DISTINCT $this
WHERE {{
    FILTER (
        STR($this) = \"urn:grafr:entity:{from_esc}\"
        || STRSTARTS(STR($this), \"urn:grafr:entity:{from_esc}/\")
        || STRSTARTS(STR($this), \"urn:grafr:entity:{from_esc}#\")
    )
    $this (gr:dependsOn|gr:calls) ?target .
    FILTER ({target_filter})
}}"
            );
            let msg =
                format!("Forbidden dependency from layer/module '{from_norm}' to {target_label}");

            triples.push(Triple::new(
                shape.clone(),
                rdf_type.clone(),
                sh("NodeShape"),
            ));
            for target_cls in [
                "CodeEntity",
                "Module",
                "TypeDefinition",
                "Callable",
                "Endpoint",
                "DataStore",
            ] {
                triples.push(Triple::new(
                    shape.clone(),
                    sh("targetClass"),
                    gr_node(target_cls),
                ));
            }
            triples.extend([
                Triple::new(shape.clone(), sh("sparql"), constraint.clone()),
                Triple::new(constraint.clone(), rdf_type, sh("SPARQLConstraint")),
                Triple::new(
                    constraint.clone(),
                    sh("message"),
                    Literal::new_simple_literal(msg),
                ),
                Triple::new(constraint.clone(), sh("prefixes"), prefixes_decl),
                Triple::new(
                    constraint,
                    sh("select"),
                    Literal::new_simple_literal(select_query),
                ),
            ]);

            Ok((shape.as_str().to_string(), triples))
        }
        ShapeTemplate::RequirePublicEndpointCuratedConcept => {
            let prefix_skos = gr_node("PrefixSkos");
            let xsd_any_uri_skos =
                NamedNode::new(format!("{XSD_NAMESPACE}anyURI")).expect("xsd:anyURI");
            let shape = gr_node("PublicEndpointCuratedConceptShape");
            let constraint = gr_node("PublicEndpointCuratedConceptConstraint");
            let select_query = "\
PREFIX gr: <https://grafr.dev/ontology/core#>
PREFIX skos: <http://www.w3.org/2004/02/skos/core#>
SELECT DISTINCT $this
WHERE {
    FILTER NOT EXISTS {
        $this gr:isPublic false .
    }
    FILTER NOT EXISTS {
        $this gr:visibility ?vis .
        FILTER (LCASE(STR(?vis)) != \"public\")
    }
    FILTER NOT EXISTS {
        ?binding a gr:SemanticBinding ;
            gr:subjectEntity $this ;
            gr:boundConcept ?concept ;
            gr:curationState ?bindingState .
        FILTER (LCASE(STR(?bindingState)) = \"curated\")
        ?concept a skos:Concept ;
            gr:curationState ?conceptState .
        FILTER (LCASE(STR(?conceptState)) = \"curated\")
        FILTER NOT EXISTS {
            ?concept gr:curationState ?otherConceptState .
            FILTER (LCASE(STR(?otherConceptState)) != \"curated\")
        }
    }
}";

            triples.extend([
                Triple::new(prefixes_decl.clone(), sh("declare"), prefix_skos.clone()),
                Triple::new(
                    prefix_skos.clone(),
                    rdf_type.clone(),
                    sh("PrefixDeclaration"),
                ),
                Triple::new(
                    prefix_skos.clone(),
                    sh("prefix"),
                    Literal::new_simple_literal("skos"),
                ),
                Triple::new(
                    prefix_skos,
                    sh("namespace"),
                    Literal::new_typed_literal(SKOS_NAMESPACE, xsd_any_uri_skos),
                ),
                Triple::new(shape.clone(), rdf_type.clone(), sh("NodeShape")),
                Triple::new(shape.clone(), sh("targetClass"), gr_node("Endpoint")),
                Triple::new(shape.clone(), sh("sparql"), constraint.clone()),
                Triple::new(constraint.clone(), rdf_type, sh("SPARQLConstraint")),
                Triple::new(
                    constraint.clone(),
                    sh("message"),
                    Literal::new_simple_literal(
                        "Public gr:Endpoint must have a Curated Domain Concept Semantic Binding",
                    ),
                ),
                Triple::new(constraint.clone(), sh("prefixes"), prefixes_decl),
                Triple::new(
                    constraint,
                    sh("select"),
                    Literal::new_simple_literal(select_query),
                ),
            ]);

            Ok((shape.as_str().to_string(), triples))
        }
    }
}

/// Installs a built-in SHACL Architectural Invariant template into `.grafr/shapes/<target_file>`
/// (defaulting to `architecture.shacl.ttl`), preserving existing shapes and guaranteeing
/// canonically sorted zero-blank-identifier Turtle output.
pub fn install_shape_template(
    worktree_root: &Path,
    template: &ShapeTemplate,
    target_file: Option<&str>,
) -> Result<InstalledShapeReport, VerifyError> {
    let canonical_root =
        fs::canonicalize(worktree_root).unwrap_or_else(|_| worktree_root.to_path_buf());
    let grafr_dir = canonical_root.join(".grafr");
    if !grafr_dir.join("ontology.ttl").is_file() {
        return Err(VerifyError::NotInitialized(
            canonical_root.display().to_string(),
        ));
    }

    let file_name = target_file.unwrap_or(DEFAULT_SHAPES_FILENAME).trim();
    if file_name.is_empty()
        || file_name.contains("..")
        || file_name.contains('/')
        || file_name.contains('\\')
        || !file_name.ends_with(".ttl")
    {
        return Err(VerifyError::InvalidTemplate(format!(
            "target shape file '{file_name}' must be a '.ttl' filename inside .grafr/shapes/"
        )));
    }

    let (shape_iri, mut triples) = generate_template_triples(template)?;
    let shapes_dir = grafr_dir.join("shapes");
    fs::create_dir_all(&shapes_dir)?;
    let shape_path = shapes_dir.join(file_name);

    if shape_path.is_file() {
        let existing_raw = fs::read_to_string(&shape_path)?;
        let existing_triples = parse_canonical_turtle(&existing_raw, file_name)?;
        triples.extend(existing_triples);
    }

    let serialized = serialize_canonical_turtle(&triples, &canonical_prefixes())?;
    let canonical_triples = parse_canonical_turtle(&serialized, file_name)?;
    atomic_write_str(&shape_path, &serialized)?;

    Ok(InstalledShapeReport {
        shape_iri,
        file_path: shape_path,
        total_triples: canonical_triples.len(),
    })
}

/// Lists all `.ttl` SHACL files under `.grafr/shapes/` along with their `sh:NodeShape` IRIs
/// and available built-in templates.
pub fn list_worktree_shapes(worktree_root: &Path) -> Result<ShapesListReport, VerifyError> {
    let canonical_root =
        fs::canonicalize(worktree_root).unwrap_or_else(|_| worktree_root.to_path_buf());
    let grafr_dir = canonical_root.join(".grafr");
    if !grafr_dir.join("ontology.ttl").is_file() {
        return Err(VerifyError::NotInitialized(
            canonical_root.display().to_string(),
        ));
    }

    let shapes_dir = grafr_dir.join("shapes");
    let paths = collect_shape_ttl_files(&shapes_dir)?;
    let node_shape_iri = format!("{SHACL_NAMESPACE}NodeShape");

    let mut files = Vec::new();
    for path in paths {
        let rel = path
            .strip_prefix(&canonical_root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        let raw = fs::read_to_string(&path)?;
        let triples = parse_canonical_turtle(&raw, &rel)?;
        let mut node_shapes: Vec<String> = triples
            .iter()
            .filter_map(|t| {
                if t.predicate.as_str() == RDF_TYPE_IRI
                    && let (NamedOrBlankNode::NamedNode(subj), Term::NamedNode(obj)) =
                        (&t.subject, &t.object)
                    && obj.as_str() == node_shape_iri
                {
                    Some(subj.as_str().to_string())
                } else {
                    None
                }
            })
            .collect();
        node_shapes.sort();
        node_shapes.dedup();
        files.push(ShapeFileSummary {
            relative_path: rel,
            node_shapes,
            triple_count: triples.len(),
        });
    }

    Ok(ShapesListReport {
        files,
        builtin_templates: builtin_template_descriptors(),
    })
}

pub(crate) fn collect_shape_ttl_files(shapes_dir: &Path) -> Result<Vec<PathBuf>, std::io::Error> {
    let mut out = Vec::new();
    if !shapes_dir.is_dir() {
        return Ok(out);
    }
    collect_ttl_recursive(shapes_dir, &mut out)?;
    out.sort();
    Ok(out)
}

fn collect_ttl_recursive(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), std::io::Error> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            collect_ttl_recursive(&path, out)?;
        } else if path.extension().and_then(|s| s.to_str()) == Some("ttl") {
            out.push(path);
        }
    }
    Ok(())
}

fn escape_sparql_str(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ => out.push(ch),
        }
    }
    out
}

fn sanitize_ident(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_underscore = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            prev_underscore = false;
        } else if !prev_underscore && !out.is_empty() {
            out.push('_');
            prev_underscore = true;
        }
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() {
        "Rule".to_string()
    } else {
        trimmed.chars().take(32).collect()
    }
}

fn deterministic_rule_stem(from_norm: &str, target_key: &str) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"grafr:shacl-forbid-dep:v1\0");
    hasher.update(from_norm.as_bytes());
    hasher.update(b"\0");
    hasher.update(target_key.as_bytes());
    let digest = hasher.finalize().to_hex();
    let short_hash = &digest[..8];
    format!(
        "{}_To_{}_{}",
        sanitize_ident(from_norm),
        sanitize_ident(target_key),
        short_hash
    )
}
