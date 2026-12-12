//! Built-in 3-way W3C RDF 1.1 Turtle/TriG semantic Git merge driver (`grafr merge-driver`).
//!
//! Merges ancestor (`%O`), ours (`%A`), and theirs (`%B`) RDF documents via 3-way set algebra:
//! `M = (A \ O) ∪ (B \ O) ∪ (A ∩ B)`
//! and enforces single-valued functional-property consistency across `(graph, subject, predicate)`.
//! When both branches make contradictory mutations to the same functional property on the same
//! subject IRI, writes a deterministic conflict report to `%A` and returns a conflict error so
//! `git merge` exits non-zero with clear diagnostics.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt;
use std::fs;
use std::path::Path;

use oxrdf::{GraphName, NamedNode, NamedOrBlankNode, Quad, Term, Triple};
use thiserror::Error;

use crate::iri::{
    GR_NAMESPACE, OWL_NAMESPACE, PROV_NAMESPACE, RDF_TYPE_IRI, SHACL_NAMESPACE, SKOS_NAMESPACE,
    canonical_prefixes,
};
use crate::rdf::{
    RdfError, atomic_write_str, cmp_quads, cmp_term, parse_canonical_trig, parse_canonical_turtle,
    serialize_canonical_trig, serialize_canonical_turtle,
};

const SINGLE_VALUED_GR_LOCAL_NAMES: &[&str] = &[
    "boundConcept",
    "curationState",
    "driftState",
    "entityKind",
    "hasParseError",
    "intentPrompt",
    "interfaceFingerprint",
    "language",
    "qualifiedName",
    "realizedBy",
    "relationKind",
    "relationPredicate",
    "relationSource",
    "relationTarget",
    "repoPath",
    "resolutionConfidence",
    "sourceEntity",
    "subjectEntity",
    "targetEntity",
];

const SINGLE_VALUED_SHACL_LOCAL_NAMES: &[&str] = &[
    "ask",
    "maxCount",
    "minCount",
    "namespace",
    "path",
    "prefix",
    "select",
    "severity",
];

const SINGLE_VALUED_PROV_LOCAL_NAMES: &[&str] = &["generatedAtTime"];

const LANGUAGE_SCOPED_SKOS_LOCAL_NAMES: &[&str] = &["definition", "prefLabel"];

/// Canonical RDF document syntax handled by the semantic merge driver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeDocumentFormat {
    Turtle,
    TriG,
}

/// Deterministic key identifying a single-valued functional slot on an RDF subject.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FunctionalPropertyKey {
    /// Empty string for `GraphName::DefaultGraph`; named graph IRI otherwise.
    pub graph_iri: String,
    pub subject_iri: String,
    pub predicate_iri: String,
    /// `Some(lowercased_lang_tag)` for language-scoped SKOS functional literals (`skos:prefLabel`,
    /// `skos:definition`); `None` for unconditionally single-valued functional predicates.
    pub language_scope: Option<String>,
}

/// Details of a contradictory 3-way mutation on a single-valued functional property.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionalPropertyConflict {
    pub key: FunctionalPropertyKey,
    pub base_values: Vec<Term>,
    pub ours_values: Vec<Term>,
    pub theirs_values: Vec<Term>,
}

impl fmt::Display for FunctionalPropertyConflict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if !self.key.graph_iri.is_empty() {
            write!(f, "graph=<{}> ", self.key.graph_iri)?;
        }
        write!(
            f,
            "subject=<{}> predicate=<{}>",
            self.key.subject_iri, self.key.predicate_iri
        )?;
        if let Some(ref lang) = self.key.language_scope
            && !lang.is_empty()
        {
            write!(f, " (@{lang})")?;
        }
        write!(
            f,
            ": base={} | ours={} | theirs={}",
            format_term_slice(&self.base_values, "<absent>"),
            format_term_slice(
                &self.ours_values,
                if self.base_values.is_empty() {
                    "<absent>"
                } else {
                    "<deleted>"
                }
            ),
            format_term_slice(
                &self.theirs_values,
                if self.base_values.is_empty() {
                    "<absent>"
                } else {
                    "<deleted>"
                }
            ),
        )
    }
}

#[derive(Debug, Error)]
pub enum MergeDriverError {
    #[error("failed reading merge input '{path}': {source}")]
    IoRead {
        path: String,
        source: std::io::Error,
    },

    #[error("failed writing merged output '{path}': {source}")]
    IoWrite { path: String, source: RdfError },

    #[error(transparent)]
    Rdf(#[from] RdfError),

    #[error("{}", format_conflict_diagnostic(.target_hint.as_deref(), .conflicts))]
    SemanticConflict {
        format: MergeDocumentFormat,
        target_hint: Option<String>,
        conflicts: Vec<FunctionalPropertyConflict>,
        conflict_report: String,
    },
}

/// Outcome of a clean 3-way semantic RDF merge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeSuccess {
    pub format: MergeDocumentFormat,
    pub statement_count: usize,
    pub rendered: String,
}

/// Performs a 3-way RDF semantic merge of `base_path` (`%O`), `ours_path` (`%A`), and
/// `theirs_path` (`%B`), overwriting `ours_path` (`%A`) in place with either canonical
/// zero-blank-node RDF (on clean merge) or a deterministic conflict report (on semantic conflict).
pub fn merge_rdf_files(
    base_path: &Path,
    ours_path: &Path,
    theirs_path: &Path,
    target_path_hint: Option<&Path>,
) -> Result<MergeSuccess, MergeDriverError> {
    let base_raw = read_input(base_path)?;
    let ours_raw = read_input(ours_path)?;
    let theirs_raw = read_input(theirs_path)?;

    let format = detect_document_format(
        target_path_hint,
        ours_path,
        theirs_path,
        base_path,
        &base_raw,
        &ours_raw,
        &theirs_raw,
    );

    match merge_rdf_strings(&base_raw, &ours_raw, &theirs_raw, format, target_path_hint) {
        Ok(outcome) => {
            atomic_write_str(ours_path, &outcome.rendered).map_err(|source| {
                MergeDriverError::IoWrite {
                    path: ours_path.display().to_string(),
                    source,
                }
            })?;
            Ok(outcome)
        }
        Err(MergeDriverError::SemanticConflict {
            format,
            target_hint,
            conflicts,
            conflict_report,
        }) => {
            atomic_write_str(ours_path, &conflict_report).map_err(|source| {
                MergeDriverError::IoWrite {
                    path: ours_path.display().to_string(),
                    source,
                }
            })?;
            Err(MergeDriverError::SemanticConflict {
                format,
                target_hint,
                conflicts,
                conflict_report,
            })
        }
        Err(other) => Err(other),
    }
}

/// Pure 3-way RDF semantic merge on raw UTF-8 strings (`base`, `ours`, `theirs`).
pub fn merge_rdf_strings(
    base_raw: &str,
    ours_raw: &str,
    theirs_raw: &str,
    format: MergeDocumentFormat,
    target_path_hint: Option<&Path>,
) -> Result<MergeSuccess, MergeDriverError> {
    let normalized_hint = target_path_hint.map(normalize_hint_path);
    let label = normalized_hint.clone().unwrap_or_else(|| match format {
        MergeDocumentFormat::Turtle => "turtle".to_string(),
        MergeDocumentFormat::TriG => "trig".to_string(),
    });

    let base_quads = parse_document_as_quads(base_raw, format, &format!("{label} (%O base)"))?;
    let ours_quads = parse_document_as_quads(ours_raw, format, &format!("{label} (%A ours)"))?;
    let theirs_quads =
        parse_document_as_quads(theirs_raw, format, &format!("{label} (%B theirs)"))?;

    let dynamic_functional =
        collect_declared_functional_predicates(&[&base_quads, &ours_quads, &theirs_quads]);

    let set_o: HashSet<Quad> = base_quads.iter().cloned().collect();
    let set_a: HashSet<Quad> = ours_quads.iter().cloned().collect();
    let set_b: HashSet<Quad> = theirs_quads.iter().cloned().collect();

    // 3-way set algebra: M = (A \ O) ∪ (B \ O) ∪ (A ∩ B)
    let mut merged_set: HashSet<Quad> = HashSet::new();
    for q in set_a.difference(&set_o) {
        merged_set.insert(q.clone());
    }
    for q in set_b.difference(&set_o) {
        merged_set.insert(q.clone());
    }
    for q in set_a.intersection(&set_b) {
        merged_set.insert(q.clone());
    }

    let mut merged_quads: Vec<Quad> = merged_set.into_iter().collect();
    merged_quads.sort_by(cmp_quads);

    let prefixes = collect_merged_prefixes(base_raw, ours_raw, theirs_raw);

    // Evaluate functional-property consistency across `(graph, subject, predicate)`.
    let conflicts = detect_functional_conflicts(
        &base_quads,
        &ours_quads,
        &theirs_quads,
        &merged_quads,
        &dynamic_functional,
    );
    if !conflicts.is_empty() {
        let conflict_report = render_deterministic_conflict_report(
            format,
            normalized_hint.as_deref(),
            &prefixes,
            &merged_quads,
            &conflicts,
            &dynamic_functional,
        )?;
        return Err(MergeDriverError::SemanticConflict {
            format,
            target_hint: normalized_hint,
            conflicts,
            conflict_report,
        });
    }

    let rendered = serialize_document(format, &merged_quads, &prefixes)?;
    Ok(MergeSuccess {
        format,
        statement_count: merged_quads.len(),
        rendered,
    })
}

fn serialize_document(
    format: MergeDocumentFormat,
    quads: &[Quad],
    prefixes: &BTreeMap<String, String>,
) -> Result<String, RdfError> {
    match format {
        MergeDocumentFormat::Turtle => {
            let triples: Vec<Triple> = quads
                .iter()
                .map(|q| Triple::new(q.subject.clone(), q.predicate.clone(), q.object.clone()))
                .collect();
            serialize_canonical_turtle(&triples, prefixes)
        }
        MergeDocumentFormat::TriG => serialize_canonical_trig(quads, prefixes),
    }
}

fn collect_declared_functional_predicates(quad_sets: &[&[Quad]]) -> HashSet<String> {
    let owl_functional = format!("{OWL_NAMESPACE}FunctionalProperty");
    let mut out = HashSet::new();
    for set in quad_sets {
        for q in *set {
            if q.predicate.as_str() == RDF_TYPE_IRI
                && let (NamedOrBlankNode::NamedNode(subj), Term::NamedNode(obj)) =
                    (&q.subject, &q.object)
                && obj.as_str() == owl_functional
            {
                out.insert(subj.as_str().to_string());
            }
        }
    }
    out
}

fn classify_functional_key(
    quad: &Quad,
    dynamic_functional: &HashSet<String>,
) -> Option<FunctionalPropertyKey> {
    let NamedOrBlankNode::NamedNode(subj) = &quad.subject else {
        return None;
    };
    let pred = quad.predicate.as_str();

    let language_scope = if let Some(local) = pred.strip_prefix(SKOS_NAMESPACE)
        && LANGUAGE_SCOPED_SKOS_LOCAL_NAMES.contains(&local)
    {
        let lang = match &quad.object {
            Term::Literal(lit) => lit
                .language()
                .map(|l| l.to_ascii_lowercase())
                .unwrap_or_default(),
            _ => String::new(),
        };
        Some(lang)
    } else if is_unconditionally_functional(pred, dynamic_functional) {
        None
    } else {
        return None;
    };

    let graph_iri = match &quad.graph_name {
        GraphName::DefaultGraph => String::new(),
        GraphName::NamedNode(n) => n.as_str().to_string(),
        GraphName::BlankNode(b) => b.as_str().to_string(),
    };

    Some(FunctionalPropertyKey {
        graph_iri,
        subject_iri: subj.as_str().to_string(),
        predicate_iri: pred.to_string(),
        language_scope,
    })
}

fn is_unconditionally_functional(pred: &str, dynamic_functional: &HashSet<String>) -> bool {
    if dynamic_functional.contains(pred) {
        return true;
    }
    if let Some(local) = pred.strip_prefix(GR_NAMESPACE) {
        return SINGLE_VALUED_GR_LOCAL_NAMES.contains(&local);
    }
    if let Some(local) = pred.strip_prefix(SHACL_NAMESPACE) {
        return SINGLE_VALUED_SHACL_LOCAL_NAMES.contains(&local);
    }
    if let Some(local) = pred.strip_prefix(PROV_NAMESPACE) {
        return SINGLE_VALUED_PROV_LOCAL_NAMES.contains(&local);
    }
    false
}

fn group_functional_values(
    quads: &[Quad],
    dynamic_functional: &HashSet<String>,
) -> BTreeMap<FunctionalPropertyKey, Vec<Term>> {
    let mut map: BTreeMap<FunctionalPropertyKey, Vec<Term>> = BTreeMap::new();
    for q in quads {
        if let Some(key) = classify_functional_key(q, dynamic_functional) {
            map.entry(key).or_default().push(q.object.clone());
        }
    }
    for vals in map.values_mut() {
        vals.sort_by(cmp_term);
        vals.dedup();
    }
    map
}

fn detect_functional_conflicts(
    base_quads: &[Quad],
    ours_quads: &[Quad],
    theirs_quads: &[Quad],
    merged_quads: &[Quad],
    dynamic_functional: &HashSet<String>,
) -> Vec<FunctionalPropertyConflict> {
    let map_o = group_functional_values(base_quads, dynamic_functional);
    let map_a = group_functional_values(ours_quads, dynamic_functional);
    let map_b = group_functional_values(theirs_quads, dynamic_functional);
    let map_m = group_functional_values(merged_quads, dynamic_functional);

    let mut all_keys: BTreeSet<FunctionalPropertyKey> = BTreeSet::new();
    all_keys.extend(map_o.keys().cloned());
    all_keys.extend(map_a.keys().cloned());
    all_keys.extend(map_b.keys().cloned());

    let mut conflicts = Vec::new();
    for key in all_keys {
        let vals_o = map_o.get(&key).map(Vec::as_slice).unwrap_or(&[]);
        let vals_a = map_a.get(&key).map(Vec::as_slice).unwrap_or(&[]);
        let vals_b = map_b.get(&key).map(Vec::as_slice).unwrap_or(&[]);
        let vals_m = map_m.get(&key).map(Vec::as_slice).unwrap_or(&[]);

        let a_changed = vals_a != vals_o;
        let b_changed = vals_b != vals_o;
        let contradictory_branch_mutation = a_changed && b_changed && vals_a != vals_b;
        let cardinality_violation = vals_m.len() > 1;

        if contradictory_branch_mutation || cardinality_violation {
            conflicts.push(FunctionalPropertyConflict {
                key,
                base_values: vals_o.to_vec(),
                ours_values: vals_a.to_vec(),
                theirs_values: vals_b.to_vec(),
            });
        }
    }
    conflicts
}

fn render_deterministic_conflict_report(
    format: MergeDocumentFormat,
    target_hint: Option<&str>,
    prefixes: &BTreeMap<String, String>,
    merged_quads: &[Quad],
    conflicts: &[FunctionalPropertyConflict],
    dynamic_functional: &HashSet<String>,
) -> Result<String, RdfError> {
    let conflict_keys: BTreeSet<&FunctionalPropertyKey> =
        conflicts.iter().map(|c| &c.key).collect();

    let non_conflicting: Vec<Quad> = merged_quads
        .iter()
        .filter(|q| {
            classify_functional_key(q, dynamic_functional)
                .as_ref()
                .is_none_or(|k| !conflict_keys.contains(k))
        })
        .cloned()
        .collect();

    let base_serialized = serialize_document(format, &non_conflicting, prefixes)?;
    let mut prefix_lines = Vec::new();
    let mut body_lines = Vec::new();
    let mut in_header = true;
    for line in base_serialized.lines() {
        if in_header && line.starts_with("@prefix ") {
            prefix_lines.push(line);
        } else if in_header && line.trim().is_empty() {
            continue;
        } else {
            in_header = false;
            body_lines.push(line);
        }
    }

    let mut report = String::new();
    report.push_str(&format!(
        "# GRAFR SEMANTIC MERGE CONFLICT REPORT ({} conflict(s))\n",
        conflicts.len()
    ));
    if let Some(target) = target_hint {
        report.push_str(&format!("# target: {target}\n"));
    }
    for (idx, conflict) in conflicts.iter().enumerate() {
        report.push_str(&format!("# [{}] {conflict}\n", idx + 1));
    }
    report.push('\n');

    for p in &prefix_lines {
        report.push_str(p);
        report.push('\n');
    }
    if !body_lines.is_empty() {
        report.push('\n');
        for b in &body_lines {
            report.push_str(b);
            report.push('\n');
        }
    }

    for conflict in conflicts {
        report.push('\n');
        report.push_str("<<<<<<< ours\n");
        report.push_str(&render_conflict_side(
            format,
            &conflict.key,
            &conflict.ours_values,
            "ours",
        ));
        report.push_str("||||||| base\n");
        report.push_str(&render_conflict_side(
            format,
            &conflict.key,
            &conflict.base_values,
            "base",
        ));
        report.push_str("=======\n");
        report.push_str(&render_conflict_side(
            format,
            &conflict.key,
            &conflict.theirs_values,
            "theirs",
        ));
        report.push_str(">>>>>>> theirs\n");
    }

    Ok(report)
}

fn render_conflict_side(
    format: MergeDocumentFormat,
    key: &FunctionalPropertyKey,
    values: &[Term],
    side_label: &str,
) -> String {
    if values.is_empty() {
        return format!(
            "# <absent in {side_label}: <{}> <{}>>\n",
            key.subject_iri, key.predicate_iri
        );
    }

    let subj = NamedNode::new_unchecked(key.subject_iri.clone());
    let pred = NamedNode::new_unchecked(key.predicate_iri.clone());
    let mut out = String::new();
    for val in values {
        let triple = Triple::new(subj.clone(), pred.clone(), val.clone());
        match format {
            MergeDocumentFormat::Turtle => {
                out.push_str(&format!("{triple} .\n"));
            }
            MergeDocumentFormat::TriG => {
                if key.graph_iri.is_empty() {
                    out.push_str(&format!("{triple} .\n"));
                } else {
                    out.push_str(&format!("<{}> {{ {triple} . }}\n", key.graph_iri));
                }
            }
        }
    }
    out
}

fn format_conflict_diagnostic(
    target_hint: Option<&str>,
    conflicts: &[FunctionalPropertyConflict],
) -> String {
    let where_label = target_hint.map(|p| format!(" in {p}")).unwrap_or_default();
    let mut msg = format!(
        "semantic RDF merge conflict{where_label} ({} contradictory functional-property mutation(s)):",
        conflicts.len()
    );
    for (idx, conflict) in conflicts.iter().enumerate() {
        msg.push_str(&format!("\n  [{}] {conflict}", idx + 1));
    }
    msg
}

fn format_term_slice(terms: &[Term], empty_placeholder: &str) -> String {
    if terms.is_empty() {
        return empty_placeholder.to_string();
    }
    let joined: Vec<String> = terms.iter().map(ToString::to_string).collect();
    joined.join(", ")
}

fn normalize_hint_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn read_input(path: &Path) -> Result<String, MergeDriverError> {
    fs::read_to_string(path).map_err(|source| MergeDriverError::IoRead {
        path: path.display().to_string(),
        source,
    })
}

fn parse_document_as_quads(
    raw: &str,
    format: MergeDocumentFormat,
    context: &str,
) -> Result<Vec<Quad>, RdfError> {
    match format {
        MergeDocumentFormat::Turtle => {
            let triples = parse_canonical_turtle(raw, context)?;
            Ok(triples
                .into_iter()
                .map(|t| Quad::new(t.subject, t.predicate, t.object, GraphName::DefaultGraph))
                .collect())
        }
        MergeDocumentFormat::TriG => parse_canonical_trig(raw, context),
    }
}

fn detect_document_format(
    target_path_hint: Option<&Path>,
    ours_path: &Path,
    theirs_path: &Path,
    base_path: &Path,
    base_raw: &str,
    ours_raw: &str,
    theirs_raw: &str,
) -> MergeDocumentFormat {
    for candidate in [
        target_path_hint,
        Some(ours_path),
        Some(theirs_path),
        Some(base_path),
    ]
    .into_iter()
    .flatten()
    {
        if let Some(ext) = candidate.extension().and_then(|e| e.to_str()) {
            if ext.eq_ignore_ascii_case("trig") {
                return MergeDocumentFormat::TriG;
            }
            if ext.eq_ignore_ascii_case("ttl") {
                return MergeDocumentFormat::Turtle;
            }
        }
    }

    // Fallback when invoked directly on extensionless temporary files without `%P`:
    // if all three inputs are valid Turtle (default graph only), emit Turtle; otherwise TriG.
    if parse_canonical_turtle(ours_raw, "probe").is_ok()
        && parse_canonical_turtle(theirs_raw, "probe").is_ok()
        && parse_canonical_turtle(base_raw, "probe").is_ok()
    {
        MergeDocumentFormat::Turtle
    } else {
        MergeDocumentFormat::TriG
    }
}

fn collect_merged_prefixes(
    base_raw: &str,
    ours_raw: &str,
    theirs_raw: &str,
) -> BTreeMap<String, String> {
    let mut prefixes = canonical_prefixes();

    for (prefix, iri) in extract_declared_prefixes(base_raw) {
        prefixes.entry(prefix).or_insert(iri);
    }

    let mut branch_candidates: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for doc in [ours_raw, theirs_raw] {
        for (prefix, iri) in extract_declared_prefixes(doc) {
            branch_candidates.entry(prefix).or_default().insert(iri);
        }
    }
    for (prefix, iris) in branch_candidates {
        if let Some(canonical_iri) = iris.into_iter().next() {
            prefixes.entry(prefix).or_insert(canonical_iri);
        }
    }

    prefixes
}

fn extract_declared_prefixes(doc: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for line in doc.lines() {
        let trimmed = line.trim();
        let rest = if let Some(r) = trimmed.strip_prefix("@prefix ") {
            Some(r.trim_end_matches('.').trim())
        } else if trimmed.len() > 7 && trimmed[..7].eq_ignore_ascii_case("prefix ") {
            Some(trimmed[7..].trim())
        } else {
            None
        };

        if let Some(decl) = rest
            && let Some((prefix_raw, iri_part)) = decl.split_once(':')
        {
            let prefix = prefix_raw.trim();
            let iri_trimmed = iri_part.trim();
            if !prefix.is_empty()
                && prefix
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
                && let Some(inner) = iri_trimmed
                    .strip_prefix('<')
                    .and_then(|s| s.strip_suffix('>'))
                && !inner.is_empty()
            {
                out.push((prefix.to_string(), inner.to_string()));
            }
        }
    }
    out
}
