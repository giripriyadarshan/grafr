//! Canonical W3C RDF 1.1 Turtle and TriG serialization & parsing.
//!
//! Enforces:
//! - Strict rejection of anonymous RDF blank identifiers (`_:...`, `[ ... ]`, `( ... )`)
//! - Canonically sorted `@prefix` declarations
//! - Deterministic total ordering of triples and quads for minimal Git diffs
//! - Atomic write-through file persistence via sibling temp-file rename

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::Path;

use oxrdf::{GraphName, NamedNodeRef, NamedOrBlankNode, Quad, QuadRef, Term, Triple, TripleRef};
use oxttl::{TriGParser, TriGSerializer, TurtleParser, TurtleSerializer};
use tempfile::NamedTempFile;
use thiserror::Error;

use crate::iri::RDF_TYPE_IRI;

#[derive(Debug, Error)]
pub enum RdfError {
    #[error("anonymous RDF blank identifiers are strictly forbidden ({context})")]
    BlankNodeForbidden { context: String },

    #[error("RDF 1.2 quoted triple terms are strictly forbidden; Grafr enforces W3C RDF 1.1 ({context})")]
    Rdf12TripleTermForbidden { context: String },

    #[error("invalid prefix IRI '{iri}' for prefix '{prefix}': {message}")]
    InvalidPrefix {
        prefix: String,
        iri: String,
        message: String,
    },

    #[error("RDF parse error in {context}: {message}")]
    Parse { context: String, message: String },

    #[error("RDF serialization error: {0}")]
    Io(#[from] std::io::Error),
}

/// Validates that a `Triple` contains zero anonymous blank nodes in subject or object position.
pub fn validate_triple_no_blank_nodes(triple: &Triple, context: &str) -> Result<(), RdfError> {
    if matches!(triple.subject, NamedOrBlankNode::BlankNode(_)) {
        return Err(RdfError::BlankNodeForbidden {
            context: format!("{context}: blank subject in {triple}"),
        });
    }
    if matches!(triple.object, Term::BlankNode(_)) {
        return Err(RdfError::BlankNodeForbidden {
            context: format!("{context}: blank object in {triple}"),
        });
    }
    if matches!(triple.object, Term::Triple(_)) {
        return Err(RdfError::Rdf12TripleTermForbidden {
            context: format!("{context}: triple-term object in {triple}"),
        });
    }
    Ok(())
}

/// Validates that a `Quad` contains zero anonymous blank nodes in graph, subject, or object position.
pub fn validate_quad_no_blank_nodes(quad: &Quad, context: &str) -> Result<(), RdfError> {
    if matches!(quad.graph_name, GraphName::BlankNode(_)) {
        return Err(RdfError::BlankNodeForbidden {
            context: format!("{context}: blank graph name in {quad}"),
        });
    }
    if matches!(quad.subject, NamedOrBlankNode::BlankNode(_)) {
        return Err(RdfError::BlankNodeForbidden {
            context: format!("{context}: blank subject in {quad}"),
        });
    }
    if matches!(quad.object, Term::BlankNode(_)) {
        return Err(RdfError::BlankNodeForbidden {
            context: format!("{context}: blank object in {quad}"),
        });
    }
    if matches!(quad.object, Term::Triple(_)) {
        return Err(RdfError::Rdf12TripleTermForbidden {
            context: format!("{context}: triple-term object in {quad}"),
        });
    }
    Ok(())
}

/// Parses a Turtle document and strictly rejects any anonymous RDF blank nodes.
pub fn parse_canonical_turtle(raw: &str, context: &str) -> Result<Vec<Triple>, RdfError> {
    let mut triples = Vec::new();
    for item in TurtleParser::new().for_slice(raw.as_bytes()) {
        let triple = item.map_err(|err| RdfError::Parse {
            context: context.to_string(),
            message: err.to_string(),
        })?;
        validate_triple_no_blank_nodes(&triple, context)?;
        triples.push(triple);
    }
    triples.sort_by(cmp_triples);
    triples.dedup();
    Ok(triples)
}

/// Parses a TriG document and strictly rejects any anonymous RDF blank nodes.
pub fn parse_canonical_trig(raw: &str, context: &str) -> Result<Vec<Quad>, RdfError> {
    let mut quads = Vec::new();
    for item in TriGParser::new().for_slice(raw.as_bytes()) {
        let quad = item.map_err(|err| RdfError::Parse {
            context: context.to_string(),
            message: err.to_string(),
        })?;
        validate_quad_no_blank_nodes(&quad, context)?;
        quads.push(quad);
    }
    quads.sort_by(cmp_quads);
    quads.dedup();
    Ok(quads)
}

/// Serializes triples as canonically sorted W3C RDF 1.1 Turtle with zero blank nodes.
pub fn serialize_canonical_turtle(
    triples: &[Triple],
    prefixes: &BTreeMap<String, String>,
) -> Result<String, RdfError> {
    for triple in triples {
        validate_triple_no_blank_nodes(triple, "turtle serializer")?;
    }

    if triples.is_empty() {
        return Ok(format_turtle_prefix_block(prefixes));
    }

    let mut sorted = triples.to_vec();
    sorted.sort_by(cmp_triples);
    sorted.dedup();

    let mut serializer = TurtleSerializer::new();
    for (prefix, iri) in prefixes {
        serializer =
            serializer
                .with_prefix(prefix, iri)
                .map_err(|err| RdfError::InvalidPrefix {
                    prefix: prefix.clone(),
                    iri: iri.clone(),
                    message: err.to_string(),
                })?;
    }

    let mut writer = serializer.for_writer(Vec::new());
    for triple in &sorted {
        writer.serialize_triple(TripleRef::new(
            triple.subject.as_ref(),
            triple.predicate.as_ref(),
            triple.object.as_ref(),
        ))?;
    }
    let bytes = writer.finish()?;
    let text = String::from_utf8(bytes).expect("oxttl outputs valid UTF-8");
    Ok(canonicalize_prefix_header(&text))
}

/// Serializes quads as canonically sorted W3C RDF 1.1 TriG with zero blank nodes.
pub fn serialize_canonical_trig(
    quads: &[Quad],
    prefixes: &BTreeMap<String, String>,
) -> Result<String, RdfError> {
    for quad in quads {
        validate_quad_no_blank_nodes(quad, "trig serializer")?;
    }

    if quads.is_empty() {
        return Ok(format_turtle_prefix_block(prefixes));
    }

    let mut sorted = quads.to_vec();
    sorted.sort_by(cmp_quads);
    sorted.dedup();

    let mut serializer = TriGSerializer::new();
    for (prefix, iri) in prefixes {
        serializer =
            serializer
                .with_prefix(prefix, iri)
                .map_err(|err| RdfError::InvalidPrefix {
                    prefix: prefix.clone(),
                    iri: iri.clone(),
                    message: err.to_string(),
                })?;
    }

    let mut writer = serializer.for_writer(Vec::new());
    for quad in &sorted {
        writer.serialize_quad(QuadRef::new(
            quad.subject.as_ref(),
            quad.predicate.as_ref(),
            quad.object.as_ref(),
            quad.graph_name.as_ref(),
        ))?;
    }
    let bytes = writer.finish()?;
    let text = String::from_utf8(bytes).expect("oxttl outputs valid UTF-8");
    Ok(canonicalize_prefix_header(&text))
}

/// Converts default-graph `Triple`s into `Quad`s residing in the specified `NamedNodeRef` graph.
pub fn triples_to_named_graph_quads(triples: &[Triple], graph: NamedNodeRef<'_>) -> Vec<Quad> {
    triples
        .iter()
        .map(|t| {
            Quad::new(
                t.subject.clone(),
                t.predicate.clone(),
                t.object.clone(),
                graph.into_owned(),
            )
        })
        .collect()
}

/// Atomically writes UTF-8 text to `target_path` by writing to a sibling temporary file,
/// syncing to disk, and performing an atomic filesystem rename.
pub fn atomic_write_str(target_path: &Path, contents: &str) -> Result<(), RdfError> {
    let parent = target_path
        .parent()
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;

    let mut temp = NamedTempFile::new_in(parent)?;
    temp.write_all(contents.as_bytes())?;
    temp.as_file().sync_all()?;
    temp.persist(target_path).map_err(|err| err.error)?;
    Ok(())
}

fn format_turtle_prefix_block(prefixes: &BTreeMap<String, String>) -> String {
    let mut out = String::new();
    for (prefix, iri) in prefixes {
        out.push_str(&format!("@prefix {prefix}: <{iri}> .\n"));
    }
    out
}

/// Ensures leading `@prefix` lines emitted by `oxttl` (which keeps an internal `HashMap`
/// for built-in prefixes) are deterministically sorted in strict lexicographical order.
fn canonicalize_prefix_header(serialized: &str) -> String {
    let mut prefix_lines = Vec::new();
    let mut body_lines = Vec::new();
    let mut in_header = true;

    for line in serialized.lines() {
        if in_header && line.starts_with("@prefix ") {
            prefix_lines.push(line);
        } else if in_header && line.trim().is_empty() {
            continue;
        } else {
            in_header = false;
            body_lines.push(line);
        }
    }

    prefix_lines.sort_unstable();
    prefix_lines.dedup();

    let mut out = String::with_capacity(serialized.len() + 2);
    for p in &prefix_lines {
        out.push_str(p);
        out.push('\n');
    }
    if !prefix_lines.is_empty() && !body_lines.is_empty() {
        out.push('\n');
    }
    for b in &body_lines {
        out.push_str(b);
        out.push('\n');
    }
    out
}

pub fn cmp_triples(a: &Triple, b: &Triple) -> Ordering {
    cmp_subject(&a.subject, &b.subject)
        .then_with(|| cmp_predicate(a.predicate.as_str(), b.predicate.as_str()))
        .then_with(|| cmp_term(&a.object, &b.object))
}

pub fn cmp_quads(a: &Quad, b: &Quad) -> Ordering {
    cmp_graph_name(&a.graph_name, &b.graph_name)
        .then_with(|| cmp_subject(&a.subject, &b.subject))
        .then_with(|| cmp_predicate(a.predicate.as_str(), b.predicate.as_str()))
        .then_with(|| cmp_term(&a.object, &b.object))
}

fn cmp_graph_name(a: &GraphName, b: &GraphName) -> Ordering {
    match (a, b) {
        (GraphName::DefaultGraph, GraphName::DefaultGraph) => Ordering::Equal,
        (GraphName::DefaultGraph, _) => Ordering::Less,
        (_, GraphName::DefaultGraph) => Ordering::Greater,
        (GraphName::NamedNode(na), GraphName::NamedNode(nb)) => na.as_str().cmp(nb.as_str()),
        (GraphName::NamedNode(_), GraphName::BlankNode(_)) => Ordering::Less,
        (GraphName::BlankNode(_), GraphName::NamedNode(_)) => Ordering::Greater,
        (GraphName::BlankNode(ba), GraphName::BlankNode(bb)) => ba.as_str().cmp(bb.as_str()),
    }
}

fn cmp_subject(a: &NamedOrBlankNode, b: &NamedOrBlankNode) -> Ordering {
    match (a, b) {
        (NamedOrBlankNode::NamedNode(na), NamedOrBlankNode::NamedNode(nb)) => {
            na.as_str().cmp(nb.as_str())
        }
        (NamedOrBlankNode::NamedNode(_), NamedOrBlankNode::BlankNode(_)) => Ordering::Less,
        (NamedOrBlankNode::BlankNode(_), NamedOrBlankNode::NamedNode(_)) => Ordering::Greater,
        (NamedOrBlankNode::BlankNode(ba), NamedOrBlankNode::BlankNode(bb)) => {
            ba.as_str().cmp(bb.as_str())
        }
    }
}

fn cmp_predicate(a: &str, b: &str) -> Ordering {
    let a_is_type = a == RDF_TYPE_IRI;
    let b_is_type = b == RDF_TYPE_IRI;
    match (a_is_type, b_is_type) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        (false, false) => a.cmp(b),
    }
}

pub fn cmp_term(a: &Term, b: &Term) -> Ordering {
    match (a, b) {
        (Term::NamedNode(na), Term::NamedNode(nb)) => na.as_str().cmp(nb.as_str()),
        (Term::NamedNode(_), _) => Ordering::Less,
        (_, Term::NamedNode(_)) => Ordering::Greater,
        (Term::Literal(la), Term::Literal(lb)) => la
            .value()
            .cmp(lb.value())
            .then_with(|| la.language().unwrap_or("").cmp(lb.language().unwrap_or("")))
            .then_with(|| la.datatype().as_str().cmp(lb.datatype().as_str())),
        (Term::Literal(_), _) => Ordering::Less,
        (_, Term::Literal(_)) => Ordering::Greater,
        (Term::BlankNode(ba), Term::BlankNode(bb)) => ba.as_str().cmp(bb.as_str()),
        (Term::BlankNode(_), Term::Triple(_)) => Ordering::Less,
        (Term::Triple(_), Term::BlankNode(_)) => Ordering::Greater,
        (Term::Triple(ta), Term::Triple(tb)) => cmp_triples(ta, tb),
    }
}
