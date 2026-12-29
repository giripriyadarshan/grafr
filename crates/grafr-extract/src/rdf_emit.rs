use std::collections::{BTreeMap, BTreeSet};

use grafr_core::iri::{
    GraphKind, RDF_TYPE_IRI, code_entity_iri, external_symbol_iri, gr_node, module_iri,
    structural_relation_iri,
};
use oxrdf::{Literal, NamedNode, Quad};

use crate::compute_interface_fingerprint;
use crate::model::{EntityKind, ExtractedFile, ResolutionConfidence};
use crate::resolve::Pass2Output;

#[derive(Debug, Clone)]
pub struct EmittedEntityDigest {
    pub entity_iri: String,
    pub repo_path: String,
    pub qualified_name: String,
    pub short_name: String,
    pub kind_group: &'static str,
    pub signature: String,
    pub body_digest: String,
    pub interface_fingerprint: String,
    pub outbound_resolved_relations: Vec<String>,
}

pub struct EmitActualOutput {
    pub quads: Vec<Quad>,
    pub entities_count: usize,
    pub parse_error_modules: usize,
    pub entity_digests: Vec<EmittedEntityDigest>,
}

pub fn emit_actual_quads(files: &[ExtractedFile], pass2: &Pass2Output) -> EmitActualOutput {
    let actual_graph = GraphKind::Actual.named_node();
    let rdf_type = NamedNode::new_unchecked(RDF_TYPE_IRI);

    let cls_code_entity = gr_node("CodeEntity");
    let cls_module = gr_node("Module");
    let cls_type_def = gr_node("TypeDefinition");
    let cls_callable = gr_node("Callable");
    let cls_endpoint = gr_node("Endpoint");
    let cls_data_store = gr_node("DataStore");
    let cls_external_sym = gr_node("ExternalSymbol");
    let cls_structural_rel = gr_node("StructuralRelation");

    let p_defines = gr_node("defines");
    let p_repo_path = gr_node("repoPath");
    let p_qualified_name = gr_node("qualifiedName");
    let p_language = gr_node("language");
    let p_visibility = gr_node("visibility");
    let p_signature = gr_node("signature");
    let p_body_digest = gr_node("bodyDigest");
    let p_start_line = gr_node("startLine");
    let p_end_line = gr_node("endLine");
    let p_doc_summary = gr_node("docSummary");
    let p_interface_fp = gr_node("interfaceFingerprint");
    let p_contract_key = gr_node("contractKey");
    let p_has_parse_error = gr_node("hasParseError");
    let p_is_test_entity = gr_node("isTestEntity");
    let p_ecosystem = gr_node("ecosystem");
    let p_package_name = gr_node("packageName");
    let p_rel_source = gr_node("relationSource");
    let p_rel_target = gr_node("relationTarget");
    let p_rel_kind = gr_node("relationKind");
    let p_res_conf = gr_node("resolutionConfidence");
    let p_calls = gr_node("calls");
    let p_depends_on = gr_node("dependsOn");
    let p_implements = gr_node("implements");
    let p_extends = gr_node("extends");
    let p_verifies = gr_node("verifies");

    let mut quads = Vec::new();
    let mut entities_count = 0usize;
    let mut parse_error_modules = 0usize;
    let mut entity_digests = Vec::new();

    let mut outbound_resolved_by_source: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for rel in &pass2.relations {
        if rel.confidence == ResolutionConfidence::Resolved {
            outbound_resolved_by_source
                .entry(rel.source_iri.clone())
                .or_default()
                .push(format!("{}:{}", rel.kind, rel.target_iri));
        }
    }
    for list in outbound_resolved_by_source.values_mut() {
        list.sort();
        list.dedup();
    }

    let push_node = |out: &mut Vec<Quad>, s: &NamedNode, p: &NamedNode, o: NamedNode| {
        out.push(Quad::new(s.clone(), p.clone(), o, actual_graph.clone()));
    };
    let push_lit = |out: &mut Vec<Quad>, s: &NamedNode, p: &NamedNode, o: Literal| {
        out.push(Quad::new(s.clone(), p.clone(), o, actual_graph.clone()));
    };

    for file in files {
        let mod_iri = module_iri(&file.repo_rel_path);
        entities_count += 1;

        push_node(&mut quads, &mod_iri, &rdf_type, cls_code_entity.clone());
        push_node(&mut quads, &mod_iri, &rdf_type, cls_module.clone());
        push_lit(
            &mut quads,
            &mod_iri,
            &p_repo_path,
            Literal::new_simple_literal(&file.repo_rel_path),
        );
        push_lit(
            &mut quads,
            &mod_iri,
            &p_qualified_name,
            Literal::new_simple_literal(&file.repo_rel_path),
        );
        push_lit(
            &mut quads,
            &mod_iri,
            &p_language,
            Literal::new_simple_literal(file.kind.language_tag()),
        );
        push_lit(
            &mut quads,
            &mod_iri,
            &p_visibility,
            Literal::new_simple_literal("public"),
        );
        push_lit(
            &mut quads,
            &mod_iri,
            &p_signature,
            Literal::new_simple_literal(&file.module_signature),
        );
        push_lit(
            &mut quads,
            &mod_iri,
            &p_body_digest,
            Literal::new_simple_literal(&file.module_body_digest),
        );
        let mod_end_line = file
            .line_count
            .max(file.entities.iter().map(|e| e.end_line).max().unwrap_or(1))
            .max(1);
        push_lit(&mut quads, &mod_iri, &p_start_line, Literal::from(1i64));
        push_lit(
            &mut quads,
            &mod_iri,
            &p_end_line,
            Literal::from(i64::from(mod_end_line)),
        );
        if let Some(ref doc) = file.module_doc_summary {
            push_lit(
                &mut quads,
                &mod_iri,
                &p_doc_summary,
                Literal::new_simple_literal(doc),
            );
        }
        let mod_resolved = outbound_resolved_by_source
            .get(mod_iri.as_str())
            .cloned()
            .unwrap_or_default();
        let mod_fp = compute_interface_fingerprint(&file.module_signature, &mod_resolved);
        push_lit(
            &mut quads,
            &mod_iri,
            &p_interface_fp,
            Literal::new_simple_literal(&mod_fp),
        );
        if file.is_test_file {
            push_lit(&mut quads, &mod_iri, &p_is_test_entity, Literal::from(true));
        }
        entity_digests.push(EmittedEntityDigest {
            entity_iri: mod_iri.as_str().to_string(),
            repo_path: file.repo_rel_path.clone(),
            qualified_name: file.repo_rel_path.clone(),
            short_name: file.repo_rel_path.clone(),
            kind_group: "module",
            signature: file.module_signature.clone(),
            body_digest: file.module_body_digest.clone(),
            interface_fingerprint: mod_fp,
            outbound_resolved_relations: mod_resolved,
        });

        if file.has_parse_error {
            parse_error_modules += 1;
            push_lit(
                &mut quads,
                &mod_iri,
                &p_has_parse_error,
                Literal::from(true),
            );
        }

        for entity in &file.entities {
            let ent_iri = code_entity_iri(&file.repo_rel_path, &entity.qualified_name);
            entities_count += 1;

            push_node(&mut quads, &mod_iri, &p_defines, ent_iri.clone());
            push_node(&mut quads, &ent_iri, &rdf_type, cls_code_entity.clone());

            match entity.kind {
                EntityKind::Module => {
                    push_node(&mut quads, &ent_iri, &rdf_type, cls_module.clone());
                }
                EntityKind::TypeDefinition => {
                    push_node(&mut quads, &ent_iri, &rdf_type, cls_type_def.clone());
                }
                EntityKind::Callable => {
                    push_node(&mut quads, &ent_iri, &rdf_type, cls_callable.clone());
                }
                EntityKind::Endpoint => {
                    push_node(&mut quads, &ent_iri, &rdf_type, cls_callable.clone());
                    push_node(&mut quads, &ent_iri, &rdf_type, cls_endpoint.clone());
                }
                EntityKind::DataStore => {
                    push_node(&mut quads, &ent_iri, &rdf_type, cls_data_store.clone());
                }
            }

            push_lit(
                &mut quads,
                &ent_iri,
                &p_repo_path,
                Literal::new_simple_literal(&file.repo_rel_path),
            );
            push_lit(
                &mut quads,
                &ent_iri,
                &p_qualified_name,
                Literal::new_simple_literal(&entity.qualified_name),
            );
            push_lit(
                &mut quads,
                &ent_iri,
                &p_language,
                Literal::new_simple_literal(file.kind.language_tag()),
            );
            push_lit(
                &mut quads,
                &ent_iri,
                &p_visibility,
                Literal::new_simple_literal(entity.visibility.as_str()),
            );
            push_lit(
                &mut quads,
                &ent_iri,
                &p_signature,
                Literal::new_simple_literal(&entity.signature),
            );
            push_lit(
                &mut quads,
                &ent_iri,
                &p_body_digest,
                Literal::new_simple_literal(&entity.body_digest),
            );
            let ent_start_line = entity.start_line.max(1);
            let ent_end_line = entity.end_line.max(ent_start_line);
            push_lit(
                &mut quads,
                &ent_iri,
                &p_start_line,
                Literal::from(i64::from(ent_start_line)),
            );
            push_lit(
                &mut quads,
                &ent_iri,
                &p_end_line,
                Literal::from(i64::from(ent_end_line)),
            );
            if let Some(ref doc) = entity.doc_summary {
                push_lit(
                    &mut quads,
                    &ent_iri,
                    &p_doc_summary,
                    Literal::new_simple_literal(doc),
                );
            }
            if entity.is_test_entity || file.is_test_file {
                push_lit(&mut quads, &ent_iri, &p_is_test_entity, Literal::from(true));
            }
            let ent_resolved = outbound_resolved_by_source
                .get(ent_iri.as_str())
                .cloned()
                .unwrap_or_default();
            let ent_fp = compute_interface_fingerprint(&entity.signature, &ent_resolved);
            push_lit(
                &mut quads,
                &ent_iri,
                &p_interface_fp,
                Literal::new_simple_literal(&ent_fp),
            );
            let mut seen_contract_keys = BTreeSet::new();
            for contract in &entity.contracts {
                if seen_contract_keys.insert(contract.key.as_str()) {
                    push_lit(
                        &mut quads,
                        &ent_iri,
                        &p_contract_key,
                        Literal::new_simple_literal(&contract.key),
                    );
                }
            }
            let kind_group = match entity.kind {
                EntityKind::Module => "module",
                EntityKind::Callable | EntityKind::Endpoint => "callable",
                EntityKind::TypeDefinition => "type",
                EntityKind::DataStore => "datastore",
            };
            let short_name = entity
                .qualified_name
                .rsplit("::")
                .next()
                .unwrap_or(&entity.qualified_name)
                .to_string();
            entity_digests.push(EmittedEntityDigest {
                entity_iri: ent_iri.as_str().to_string(),
                repo_path: file.repo_rel_path.clone(),
                qualified_name: entity.qualified_name.clone(),
                short_name,
                kind_group,
                signature: entity.signature.clone(),
                body_digest: entity.body_digest.clone(),
                interface_fingerprint: ent_fp,
                outbound_resolved_relations: ent_resolved,
            });
        }
    }

    // External Symbols
    for ext in &pass2.external_symbols {
        let ext_iri = external_symbol_iri(&ext.ecosystem, &ext.package, ext.symbol.as_deref());
        push_node(&mut quads, &ext_iri, &rdf_type, cls_external_sym.clone());
        push_lit(
            &mut quads,
            &ext_iri,
            &p_ecosystem,
            Literal::new_simple_literal(&ext.ecosystem),
        );
        push_lit(
            &mut quads,
            &ext_iri,
            &p_package_name,
            Literal::new_simple_literal(&ext.package),
        );
        if let Some(ref sym) = ext.symbol {
            push_lit(
                &mut quads,
                &ext_iri,
                &p_qualified_name,
                Literal::new_simple_literal(sym),
            );
        }
    }

    // Reified Structural Relations + direct Resolved edges
    for rel in &pass2.relations {
        let Ok(src_node) = NamedNode::new(rel.source_iri.clone()) else {
            continue;
        };
        let Ok(dst_node) = NamedNode::new(rel.target_iri.clone()) else {
            continue;
        };
        let rel_iri = structural_relation_iri(&rel.source_iri, rel.kind, &rel.target_iri);
        push_node(&mut quads, &rel_iri, &rdf_type, cls_structural_rel.clone());
        push_node(&mut quads, &rel_iri, &p_rel_source, src_node.clone());
        push_node(&mut quads, &rel_iri, &p_rel_target, dst_node.clone());
        push_lit(
            &mut quads,
            &rel_iri,
            &p_rel_kind,
            Literal::new_simple_literal(rel.kind),
        );
        push_lit(
            &mut quads,
            &rel_iri,
            &p_res_conf,
            Literal::new_simple_literal(rel.confidence.as_str()),
        );

        if rel.confidence == ResolutionConfidence::Resolved {
            match rel.kind {
                "calls" => push_node(&mut quads, &src_node, &p_calls, dst_node),
                "dependsOn" => push_node(&mut quads, &src_node, &p_depends_on, dst_node),
                "implements" => push_node(&mut quads, &src_node, &p_implements, dst_node),
                "extends" => push_node(&mut quads, &src_node, &p_extends, dst_node),
                "verifies" => push_node(&mut quads, &src_node, &p_verifies, dst_node),
                _ => {}
            }
        }
    }

    EmitActualOutput {
        quads,
        entities_count,
        parse_error_modules,
        entity_digests,
    }
}
