use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::{Mutex, OnceLock};

use grafr_core::iri::{DESIRED_GRAPH_IRI, GR_NAMESPACE, RDF_TYPE_IRI};
use grafr_verify::governance::{compute_governance_baseline_hash, evaluate_governance_integrity};
use grafr_verify::report::GovernanceViolationKind;
use grafr_verify::shacl_gate::filter_and_normalize_actual_relations;
use grafr_verify::trust::{TRUST_STORE_ENV_VAR, resolve_trust_store_path};
use oxrdf::{Literal, NamedNode, NamedOrBlankNode, Term, Triple};
use proptest::prelude::*;
use tempfile::TempDir;

fn git_cmd(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .expect("invoke git");
    assert!(
        out.status.success(),
        "git {:?} failed: stdout={} stderr={}",
        args,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[derive(Debug, Clone)]
enum DesiredMutation {
    AddValidSingle {
        req_idx: usize,
        entity_idx: usize,
    },
    ReplaceValidSingle {
        req_idx: usize,
        entity_idx: usize,
    },
    DuplicateValidBinding {
        req_idx: usize,
        ent_a: usize,
        ent_b: usize,
    },
    InvalidObjectExternalIri {
        req_idx: usize,
    },
    InvalidObjectEmptyEntityIri {
        req_idx: usize,
    },
    InvalidObjectSelfBinding {
        req_idx: usize,
    },
    InvalidObjectLiteral {
        req_idx: usize,
    },
    AttachToForbidRelation {
        entity_idx: usize,
    },
    AttachInWrongGraph {
        req_idx: usize,
        entity_idx: usize,
    },
    DeleteProtectedRequirement,
    ReorderOnly,
}

fn arb_desired_mutation() -> impl Strategy<Value = DesiredMutation> {
    prop_oneof![
        (0usize..2, 0usize..4).prop_map(|(req_idx, entity_idx)| DesiredMutation::AddValidSingle {
            req_idx,
            entity_idx,
        }),
        (0usize..2, 0usize..4).prop_map(|(req_idx, entity_idx)| {
            DesiredMutation::ReplaceValidSingle {
                req_idx,
                entity_idx,
            }
        }),
        (0usize..2, 0usize..4, 0usize..4).prop_map(|(req_idx, ent_a, ent_b)| {
            DesiredMutation::DuplicateValidBinding {
                req_idx,
                ent_a,
                ent_b: if ent_a == ent_b {
                    (ent_b + 1) % 4
                } else {
                    ent_b
                },
            }
        }),
        (0usize..2).prop_map(|req_idx| DesiredMutation::InvalidObjectExternalIri { req_idx }),
        (0usize..2).prop_map(|req_idx| DesiredMutation::InvalidObjectEmptyEntityIri { req_idx }),
        (0usize..2).prop_map(|req_idx| DesiredMutation::InvalidObjectSelfBinding { req_idx }),
        (0usize..2).prop_map(|req_idx| DesiredMutation::InvalidObjectLiteral { req_idx }),
        (0usize..4).prop_map(|entity_idx| DesiredMutation::AttachToForbidRelation { entity_idx }),
        (0usize..2, 0usize..4).prop_map(|(req_idx, entity_idx)| {
            DesiredMutation::AttachInWrongGraph {
                req_idx,
                entity_idx,
            }
        }),
        Just(DesiredMutation::DeleteProtectedRequirement),
        Just(DesiredMutation::ReorderOnly),
    ]
}

fn render_desired_trig(desired_lines: &[String], actual_lines: &[String], reverse: bool) -> String {
    let mut d = desired_lines.to_vec();
    if reverse {
        d.reverse();
    }
    let mut out = String::from("@prefix gr: <https://grafr.dev/ontology/core#> .\n\n");
    out.push_str(&format!("<{DESIRED_GRAPH_IRI}> {{\n"));
    for line in d {
        out.push_str("  ");
        out.push_str(&line);
        out.push('\n');
    }
    out.push_str("}\n");
    if !actual_lines.is_empty() {
        out.push_str("\n<urn:grafr:graph:actual> {\n");
        for line in actual_lines {
            out.push_str("  ");
            out.push_str(line);
            out.push('\n');
        }
        out.push_str("}\n");
    }
    out
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    #[test]
    fn prop_governance_git_delta_and_blake3_projection_parity(
        base_r0_bound in proptest::option::of(0usize..4),
        base_r1_bound in proptest::option::of(0usize..4),
        mutation in arb_desired_mutation(),
    ) {
        let tmp = TempDir::new().expect("temp dir");
        let repo = tmp.path();
        git_cmd(repo, &["init", "-b", "main"]);
        git_cmd(repo, &["config", "user.email", "test@grafr.dev"]);
        git_cmd(repo, &["config", "user.name", "Grafr Test"]);

        fs::create_dir_all(repo.join(".grafr")).expect("mkdir .grafr");
        fs::write(
            repo.join(".grafr/ontology.ttl"),
            "@prefix owl: <http://www.w3.org/2002/07/owl#> .\n",
        )
        .expect("write ontology");
        fs::write(repo.join(".grafr/config.toml"), "[daemon]\npreferred_port = 7878\n")
            .expect("write config");

        let reqs = [
            "urn:grafr:plan:require-entity:r0",
            "urn:grafr:plan:require-entity:r1",
        ];
        let forbid = "urn:grafr:plan:forbid-relation:f0";
        let entities = [
            "urn:grafr:entity:src/mod.rs#E0",
            "urn:grafr:entity:src/mod.rs#E1",
            "urn:grafr:entity:src/mod.rs#E2",
            "urn:grafr:entity:src/mod.rs#E3",
        ];

        let mut base_lines = vec![
            format!("<{}> a gr:RequireEntity ; gr:intentPrompt \"req 0\" .", reqs[0]),
            format!("<{}> a gr:RequireEntity ; gr:intentPrompt \"req 1\" .", reqs[1]),
            format!("<{forbid}> a gr:ForbidRelation ; gr:relationSource <urn:grafr:entity:src/a.rs> ; gr:relationTarget <urn:grafr:entity:src/b.rs> ."),
        ];
        let base_bindings = [base_r0_bound, base_r1_bound];
        for (idx, bound) in base_bindings.iter().enumerate() {
            if let Some(ent_idx) = bound {
                base_lines.push(format!("<{}> gr:realizedBy <{}> .", reqs[idx], entities[*ent_idx]));
            }
        }

        fs::write(
            repo.join(".grafr/desired.trig"),
            render_desired_trig(&base_lines, &[], false),
        )
        .expect("write base desired");
        git_cmd(repo, &["add", "."]);
        git_cmd(repo, &["commit", "-m", "baseline"]);

        let baseline_hash = compute_governance_baseline_hash(repo).expect("compute baseline hash");

        // Build mutated working-tree `.grafr/desired.trig`.
        let mut work_desired = vec![
            format!("<{}> a gr:RequireEntity ; gr:intentPrompt \"req 0\" .", reqs[0]),
            format!("<{}> a gr:RequireEntity ; gr:intentPrompt \"req 1\" .", reqs[1]),
            format!("<{forbid}> a gr:ForbidRelation ; gr:relationSource <urn:grafr:entity:src/a.rs> ; gr:relationTarget <urn:grafr:entity:src/b.rs> ."),
        ];
        let mut work_actual = Vec::new();
        let mut work_bindings = base_bindings;
        let mut reverse = false;
        let mut expected_pass = true;
        let mut expected_git_added = 0usize;

        match mutation {
            DesiredMutation::AddValidSingle { req_idx, entity_idx } => {
                if work_bindings[req_idx].is_none() {
                    work_bindings[req_idx] = Some(entity_idx);
                    expected_git_added = 1;
                } else if work_bindings[req_idx] != Some(entity_idx) {
                    // Adding a second distinct binding to an already-bound RequireEntity is rejected.
                    work_desired.push(format!("<{}> gr:realizedBy <{}> .", reqs[req_idx], entities[entity_idx]));
                    expected_pass = false;
                }
            }
            DesiredMutation::ReplaceValidSingle { req_idx, entity_idx } => {
                if base_bindings[req_idx] != Some(entity_idx) {
                    expected_git_added = 1;
                }
                work_bindings[req_idx] = Some(entity_idx);
            }
            DesiredMutation::DuplicateValidBinding { req_idx, ent_a, ent_b } => {
                work_bindings[req_idx] = Some(ent_a);
                work_desired.push(format!("<{}> gr:realizedBy <{}> .", reqs[req_idx], entities[ent_b]));
                expected_pass = false;
            }
            DesiredMutation::InvalidObjectExternalIri { req_idx } => {
                work_desired.push(format!("<{}> gr:realizedBy <https://evil.example/not-entity> .", reqs[req_idx]));
                expected_pass = false;
            }
            DesiredMutation::InvalidObjectEmptyEntityIri { req_idx } => {
                work_desired.push(format!("<{}> gr:realizedBy <urn:grafr:entity:> .", reqs[req_idx]));
                expected_pass = false;
            }
            DesiredMutation::InvalidObjectSelfBinding { req_idx } => {
                work_desired.push(format!("<{}> gr:realizedBy <{}> .", reqs[req_idx], reqs[req_idx]));
                expected_pass = false;
            }
            DesiredMutation::InvalidObjectLiteral { req_idx } => {
                work_desired.push(format!("<{}> gr:realizedBy \"not-an-iri\" .", reqs[req_idx]));
                expected_pass = false;
            }
            DesiredMutation::AttachToForbidRelation { entity_idx } => {
                work_desired.push(format!("<{forbid}> gr:realizedBy <{}> .", entities[entity_idx]));
                expected_pass = false;
            }
            DesiredMutation::AttachInWrongGraph { req_idx, entity_idx } => {
                work_actual.push(format!("<{}> gr:realizedBy <{}> .", reqs[req_idx], entities[entity_idx]));
                expected_pass = false;
            }
            DesiredMutation::DeleteProtectedRequirement => {
                work_desired.pop();
                expected_pass = false;
            }
            DesiredMutation::ReorderOnly => {
                reverse = true;
            }
        }

        for (idx, bound) in work_bindings.iter().enumerate() {
            if let Some(ent_idx) = bound {
                work_desired.push(format!("<{}> gr:realizedBy <{}> .", reqs[idx], entities[*ent_idx]));
            }
        }

        fs::write(
            repo.join(".grafr/desired.trig"),
            render_desired_trig(&work_desired, &work_actual, reverse),
        )
        .expect("write mutated desired");

        let git_report = evaluate_governance_integrity(repo, "HEAD", false).expect("git eval");
        let hash_report =
            evaluate_governance_integrity(repo, &baseline_hash, false).expect("blake3 eval");

        prop_assert_eq!(git_report.passed, expected_pass, "git report: {:?}", git_report);
        prop_assert_eq!(hash_report.passed, expected_pass, "hash report: {:?}", hash_report);
        prop_assert_eq!(git_report.passed, hash_report.passed);

        if expected_pass {
            let expected_total_valid = work_bindings.iter().filter(|b| b.is_some()).count();
            prop_assert_eq!(git_report.authorized_realized_by_count, expected_git_added);
            prop_assert_eq!(hash_report.authorized_realized_by_count, expected_total_valid);
        } else {
            prop_assert!(!git_report.violations.is_empty());
            prop_assert!(!hash_report.violations.is_empty());
            prop_assert!(
                git_report
                    .violations
                    .iter()
                    .all(|v| v.kind == GovernanceViolationKind::UnauthorizedPlanEdit),
                "unexpected git violation kind: {:?}",
                git_report.violations
            );
        }
    }
}

#[derive(Debug, Clone)]
struct GeneratedEdge {
    src_mod: usize,
    dst_mod: usize,
    dst_is_ext: bool,
    is_calls: bool,
    has_resolved: bool,
    has_heuristic: bool,
    has_direct_depends: bool,
    has_direct_calls: bool,
}

fn arb_edge() -> impl Strategy<Value = GeneratedEdge> {
    (
        0usize..3,
        0usize..3,
        any::<bool>(),
        any::<bool>(),
        any::<bool>(),
        any::<bool>(),
        any::<bool>(),
        any::<bool>(),
    )
        .prop_map(
            |(
                src_mod,
                dst_mod,
                dst_is_ext,
                is_calls,
                has_resolved,
                has_heuristic,
                has_direct_depends,
                has_direct_calls,
            )| GeneratedEdge {
                src_mod,
                dst_mod,
                dst_is_ext,
                is_calls,
                has_resolved,
                has_heuristic,
                has_direct_depends,
                has_direct_calls,
            },
        )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn prop_heuristic_relation_filter_never_leaks_heuristic_only_edges(
        edges in prop::collection::vec(arb_edge(), 0..20),
    ) {
        let rdf_type = NamedNode::new_unchecked(RDF_TYPE_IRI);
        let module_cls = NamedNode::new(format!("{GR_NAMESPACE}Module")).unwrap();
        let callable_cls = NamedNode::new(format!("{GR_NAMESPACE}Callable")).unwrap();
        let ext_cls = NamedNode::new(format!("{GR_NAMESPACE}ExternalSymbol")).unwrap();
        let rel_cls = NamedNode::new(format!("{GR_NAMESPACE}StructuralRelation")).unwrap();
        let p_defines = NamedNode::new(format!("{GR_NAMESPACE}defines")).unwrap();
        let p_src = NamedNode::new(format!("{GR_NAMESPACE}relationSource")).unwrap();
        let p_dst = NamedNode::new(format!("{GR_NAMESPACE}relationTarget")).unwrap();
        let p_kind = NamedNode::new(format!("{GR_NAMESPACE}relationKind")).unwrap();
        let p_conf = NamedNode::new(format!("{GR_NAMESPACE}resolutionConfidence")).unwrap();
        let p_depends = NamedNode::new(format!("{GR_NAMESPACE}dependsOn")).unwrap();
        let p_calls = NamedNode::new(format!("{GR_NAMESPACE}calls")).unwrap();

        let modules = [
            "urn:grafr:entity:src/m0.rs",
            "urn:grafr:entity:src/m1.rs",
            "urn:grafr:entity:src/m2.rs",
        ];
        let callables = [
            "urn:grafr:entity:src/m0.rs#fn0",
            "urn:grafr:entity:src/m1.rs#fn1",
            "urn:grafr:entity:src/m2.rs#fn2",
        ];
        let externals = [
            "urn:grafr:ext:cargo:ext0#Sym",
            "urn:grafr:ext:cargo:ext1#Sym",
            "urn:grafr:ext:cargo:ext2#Sym",
        ];

        let mut actual_triples = Vec::new();
        for i in 0..3 {
            let m = NamedNode::new(modules[i]).unwrap();
            let c = NamedNode::new(callables[i]).unwrap();
            let e = NamedNode::new(externals[i]).unwrap();
            actual_triples.push(Triple::new(m.clone(), rdf_type.clone(), module_cls.clone()));
            actual_triples.push(Triple::new(c.clone(), rdf_type.clone(), callable_cls.clone()));
            actual_triples.push(Triple::new(m, p_defines.clone(), c));
            actual_triples.push(Triple::new(e, rdf_type.clone(), ext_cls.clone()));
        }

        let mut excluded_iris = BTreeSet::new();
        let mut heuristic_tainted_pairs = BTreeSet::new();
        let mut resolved_supported_pairs = BTreeSet::new();
        let mut expected_heuristic_count = 0usize;

        for (idx, edge) in edges.iter().enumerate() {
            let src_iri = callables[edge.src_mod];
            let src_mod_iri = modules[edge.src_mod];
            let dst_iri = if edge.dst_is_ext {
                externals[edge.dst_mod]
            } else {
                callables[edge.dst_mod]
            };
            let dst_mod_iri = modules[edge.dst_mod];
            let kind_str = if edge.is_calls { "calls" } else { "dependsOn" };

            let src_node = NamedNode::new(src_iri).unwrap();
            let dst_node = NamedNode::new(dst_iri).unwrap();

            if edge.has_direct_depends {
                actual_triples.push(Triple::new(src_node.clone(), p_depends.clone(), dst_node.clone()));
            }
            if edge.has_direct_calls {
                actual_triples.push(Triple::new(src_node.clone(), p_calls.clone(), dst_node.clone()));
            }

            if edge.has_resolved {
                let rel_node = NamedNode::new(format!("urn:grafr:relation:res_{idx}")).unwrap();
                actual_triples.push(Triple::new(rel_node.clone(), rdf_type.clone(), rel_cls.clone()));
                actual_triples.push(Triple::new(rel_node.clone(), p_src.clone(), src_node.clone()));
                actual_triples.push(Triple::new(rel_node.clone(), p_dst.clone(), dst_node.clone()));
                actual_triples.push(Triple::new(
                    rel_node.clone(),
                    p_kind.clone(),
                    Literal::new_simple_literal(kind_str),
                ));
                actual_triples.push(Triple::new(
                    rel_node,
                    p_conf.clone(),
                    Literal::new_simple_literal("resolved"),
                ));

                resolved_supported_pairs.insert((src_iri.to_string(), dst_iri.to_string()));
                if edge.dst_is_ext {
                    resolved_supported_pairs.insert((src_mod_iri.to_string(), dst_iri.to_string()));
                } else if src_mod_iri != dst_mod_iri {
                    resolved_supported_pairs
                        .insert((src_mod_iri.to_string(), dst_mod_iri.to_string()));
                }
            }

            if edge.has_heuristic {
                expected_heuristic_count += 1;
                let rel_iri = format!("urn:grafr:relation:heu_{idx}");
                excluded_iris.insert(rel_iri.clone());
                let rel_node = NamedNode::new(rel_iri).unwrap();
                actual_triples.push(Triple::new(rel_node.clone(), rdf_type.clone(), rel_cls.clone()));
                actual_triples.push(Triple::new(rel_node.clone(), p_src.clone(), src_node.clone()));
                actual_triples.push(Triple::new(rel_node.clone(), p_dst.clone(), dst_node.clone()));
                actual_triples.push(Triple::new(
                    rel_node.clone(),
                    p_kind.clone(),
                    Literal::new_simple_literal(kind_str),
                ));
                actual_triples.push(Triple::new(
                    rel_node,
                    p_conf.clone(),
                    Literal::new_simple_literal("heuristic"),
                ));

                heuristic_tainted_pairs.insert((src_iri.to_string(), dst_iri.to_string()));
                if edge.dst_is_ext {
                    heuristic_tainted_pairs.insert((src_mod_iri.to_string(), dst_iri.to_string()));
                } else if src_mod_iri != dst_mod_iri {
                    heuristic_tainted_pairs
                        .insert((src_mod_iri.to_string(), dst_mod_iri.to_string()));
                }
            }
        }

        let (filtered, filtered_count) =
            filter_and_normalize_actual_relations(&actual_triples, false);
        prop_assert_eq!(filtered_count, expected_heuristic_count);

        for t in &filtered {
            if let NamedOrBlankNode::NamedNode(s) = &t.subject {
                prop_assert!(
                    !excluded_iris.contains(s.as_str()),
                    "excluded heuristic relation leaked as subject: {t}"
                );
            }
            if let Term::NamedNode(o) = &t.object {
                prop_assert!(
                    !excluded_iris.contains(o.as_str()),
                    "excluded heuristic relation leaked as object: {t}"
                );
            }

            if (t.predicate == p_depends || t.predicate == p_calls)
                && let (NamedOrBlankNode::NamedNode(s), Term::NamedNode(o)) = (&t.subject, &t.object)
            {
                let pair = (s.as_str().to_string(), o.as_str().to_string());
                if heuristic_tainted_pairs.contains(&pair) {
                    prop_assert!(
                        resolved_supported_pairs.contains(&pair),
                        "heuristic-only direct edge leaked into normalized graph: {t}"
                    );
                }
            }
        }

        // With `include_heuristic = true`, nothing is filtered.
        let (_, included_filtered_count) =
            filter_and_normalize_actual_relations(&actual_triples, true);
        prop_assert_eq!(included_filtered_count, 0);
    }
}

fn trust_env_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

struct EnvRestore {
    prev: Option<String>,
}

impl EnvRestore {
    fn set(val: &str) -> Self {
        let prev = std::env::var(TRUST_STORE_ENV_VAR).ok();
        // Guarded by `trust_env_lock()` across this test binary.
        unsafe {
            std::env::set_var(TRUST_STORE_ENV_VAR, val);
        }
        Self { prev }
    }
}

impl Drop for EnvRestore {
    fn drop(&mut self) {
        unsafe {
            match &self.prev {
                Some(v) => std::env::set_var(TRUST_STORE_ENV_VAR, v),
                None => std::env::remove_var(TRUST_STORE_ENV_VAR),
            }
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn prop_trust_store_path_rejects_nested_dotdot_and_symlink_escapes_into_worktree(
        segments in prop::collection::vec("[a-z]{1,6}", 1..4),
    ) {
        let _guard = trust_env_lock().lock().unwrap_or_else(|e| e.into_inner());

        let tmp = TempDir::new().expect("temp dir");
        let root = fs::canonicalize(tmp.path()).expect("canon tmp");
        let repo = root.join("repo");
        let sibling_repo2 = root.join("repo2");
        let outside = root.join("outside");
        fs::create_dir_all(&repo).expect("mkdir repo");
        fs::create_dir_all(&sibling_repo2).expect("mkdir repo2");
        fs::create_dir_all(&outside).expect("mkdir outside");

        let nested_rel = segments.join("/");

        // 1. Nested non-existent path inside worktree must be rejected.
        let inside_nested = repo.join(&nested_rel).join("trust.json");
        {
            let _env = EnvRestore::set(inside_nested.to_str().unwrap());
            prop_assert!(
                resolve_trust_store_path(&repo).is_err(),
                "expected rejection for inside nested path: {}",
                inside_nested.display()
            );
        }

        // 2. Outside path traversing back into worktree via `..` must be rejected.
        let dotdot_escape = outside.join("..").join("repo").join(&nested_rel).join("trust.json");
        {
            let _env = EnvRestore::set(dotdot_escape.to_str().unwrap());
            prop_assert!(
                resolve_trust_store_path(&repo).is_err(),
                "expected rejection for dotdot escape into worktree: {}",
                dotdot_escape.display()
            );
        }

        // 3. Non-existent nested directories followed by `..` back into worktree must be rejected.
        let mut fake_climb = outside.clone();
        for seg in &segments {
            fake_climb.push(seg);
        }
        for _ in 0..=segments.len() {
            fake_climb.push("..");
        }
        fake_climb.push("repo");
        fake_climb.push(&nested_rel);
        fake_climb.push("trust.json");
        {
            let _env = EnvRestore::set(fake_climb.to_str().unwrap());
            prop_assert!(
                resolve_trust_store_path(&repo).is_err(),
                "expected rejection for fake-dir dotdot escape: {}",
                fake_climb.display()
            );
        }

        // 4. Symlink pointing to worktree and dangling symlink pointing inside worktree must be rejected.
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;

            let link_to_repo = root.join("link_to_repo");
            symlink(&repo, &link_to_repo).expect("symlink to repo");
            let via_symlink = link_to_repo.join(&nested_rel).join("trust.json");
            {
                let _env = EnvRestore::set(via_symlink.to_str().unwrap());
                prop_assert!(
                    resolve_trust_store_path(&repo).is_err(),
                    "expected rejection for symlink escape into worktree: {}",
                    via_symlink.display()
                );
            }

            let dangling_link = root.join("dangling_into_repo");
            symlink(repo.join(&nested_rel).join("trust.json"), &dangling_link)
                .expect("dangling symlink");
            {
                let _env = EnvRestore::set(dangling_link.to_str().unwrap());
                prop_assert!(
                    resolve_trust_store_path(&repo).is_err(),
                    "expected rejection for dangling symlink into worktree: {}",
                    dangling_link.display()
                );
            }
        }

        // 5. Sibling directory sharing string prefix (`repo2`) must be accepted.
        let sibling_path = sibling_repo2.join(&nested_rel).join("trust.json");
        {
            let _env = EnvRestore::set(sibling_path.to_str().unwrap());
            prop_assert!(
                resolve_trust_store_path(&repo).is_ok(),
                "sibling prefix directory should be allowed: {}",
                sibling_path.display()
            );
        }

        // 6. Genuine external path outside worktree must be accepted.
        let outside_path = outside.join(&nested_rel).join("trust.json");
        {
            let _env = EnvRestore::set(outside_path.to_str().unwrap());
            prop_assert!(
                resolve_trust_store_path(&repo).is_ok(),
                "external path should be allowed: {}",
                outside_path.display()
            );
        }
    }
}
