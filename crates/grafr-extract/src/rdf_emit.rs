use std::collections::BTreeMap;

use grafr_core::iri::{
    GraphKind, RDF_TYPE_IRI, code_entity_iri, external_symbol_iri, gr_node, module_iri,
    structural_relation_iri,
};
use oxrdf::{Literal, NamedNode, Quad};

use crate::compute_interface_fingerprint;
use crate::model::{EntityKind, ExtractedFile, ResolutionConfidence};
use crate::resolve::Pass2Output;

pub fn emit_actual_quads(files: &[ExtractedFile], pass2: &Pass2Output) -> (Vec<Quad>, usize, usize) {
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
    let p_interface_fp = gr_node("interfaceFingerprint");
    let p_contract_key = gr_node("contractKey");
    let p_has_parse_error = gr_node("hasParseError");
    let p_ecosystem = gr_node("ecosystem");
    let p_package_name = gr_node("packageName");
    let p_rel_source = gr_node("relationSource");
    let p_rel_target = gr_node("relationTarget");
    let p_rel_kind = gr_node("relationKind");
    let p_res_conf = gr_node("resolutionConfidence");
    let p_calls = gr_node("calls");
    let p_depends_on = gr_node("dependsOn");

    let mut quads = Vec::new();
    let mut entities_count = 0usize;
    let mut parse_error_modules = 0usize;

    let mut outbound_resolved_by_source: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for rel in &pass2.relations {
        if rel.confidence == ResolutionConfidence::Resolved {
            outbound_resolved_by_source
                .entry(rel.source_iri.clone())
                .or_default()
                .push(format!("{}:{}", rel.kind, rel.target_iri));
        }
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
        let mod_resolved = outbound_resolved_by_source
            .get(mod_iri.as_str())
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let mod_fp = compute_interface_fingerprint(&file.module_signature, mod_resolved);
        push_lit(
            &mut quads,
            &mod_iri,
            &p_interface_fp,
            Literal::new_simple_literal(&mod_fp),
        );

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
            let ent_resolved = outbound_resolved_by_source
                .get(ent_iri.as_str())
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let ent_fp = compute_interface_fingerprint(&entity.signature, ent_resolved);
            push_lit(
                &mut quads,
                &ent_iri,
                &p_interface_fp,
                Literal::new_simple_literal(&ent_fp),
            );
            for contract in &entity.contracts {
                push_lit(
                    &mut quads,
                    &ent_iri,
                    &p_contract_key,
                    Literal::new_simple_literal(&contract.key),
                );
            }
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
                _ => {}
            }
        }
    }

    (quads, entities_count, parse_error_modules)
}
